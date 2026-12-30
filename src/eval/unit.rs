//! Evaluation of a project module together with the modules it imports, for `emet test`
//! (Emet ADR 0145).
//!
//! Every module of an [`EvalUnit`] is lowered in its own [`ModuleScope`], the entry module
//! included, so a definition means the same whether a test is in its module or imports it.

use super::*;

/// The unit of evaluation: an entry module and the modules it can reach.
#[derive(Debug, Clone)]
pub(crate) struct EvalUnit {
    pub entry: Arc<Module>,
    pub entry_key: String,
    /// The modules of the project in dependency order, the entry included, so that the units
    /// of all files of a project share one list. Empty for a standalone file.
    pub imported: Arc<[ImportedEvalModule]>,
    pub class_sites: Arc<BTreeMap<String, ResolvedClassSites>>,
    /// From the key of a module to the names it can use, qualified ones included, and the
    /// Haskell names they refer to.
    pub haskell_names: Arc<BTreeMap<String, BTreeMap<String, HaskellName>>>,
}

impl EvalUnit {
    /// A module that can only import the standard library. `class_sites` are empty when its
    /// types were not checked.
    pub(crate) fn standalone(entry: Arc<Module>, class_sites: ResolvedClassSites) -> Self {
        let entry_key = "package".to_owned();
        Self {
            entry,
            class_sites: Arc::new(BTreeMap::from([(entry_key.clone(), class_sites)])),
            entry_key,
            imported: Arc::from([]),
            haskell_names: Arc::default(),
        }
    }

    /// The modules the entry reaches through imports, the entry included, in dependency order.
    fn reachable_modules(&self) -> Vec<&ImportedEvalModule> {
        let mut reached = BTreeSet::new();
        let mut work = vec![self.entry_key.as_str()];
        while let Some(key) = work.pop() {
            if let Some(module) = self.imported.iter().find(|m| m.module_key == key)
                && reached.insert(key)
            {
                work.extend(
                    module
                        .resolved_imports
                        .iter()
                        .map(|i| i.target_key.as_str()),
                );
            }
        }
        self.imported
            .iter()
            .filter(|m| reached.contains(m.module_key.as_str()))
            .collect()
    }
}

/// A Haskell name as a module sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HaskellName {
    /// The name shown in diagnostics, such as `h::inc`.
    pub qualified: String,
    pub is_constructor: bool,
}

/// The names that the expressions of one module can use. Its constructors are in
/// [`Program::module_ctors`].
pub(super) struct ModuleScope {
    /// Indices into [`Program::fn_table`] by name, with `alias::name` for a qualified name.
    pub(super) functions: BTreeMap<String, usize>,
    /// The aliases before the `::` of a qualified name.
    qualifiers: BTreeSet<String>,
    class_method_indices: BTreeMap<String, usize>,
    /// The keys in [`Program::class_methods`] of the methods of user classes.
    pub(super) class_method_keys: BTreeMap<String, Rc<str>>,
    std_unqualified: BTreeMap<String, (&'static str, usize)>,
    /// The Haskell functions usable without an alias. They hide the names of the standard
    /// library, as in the type checker, so that a test does not run the wrong function.
    haskell_functions: BTreeSet<String>,
    env: Env,
}

impl ModuleScope {
    /// Whether `name` is a Haskell function rather than a name of the standard library.
    pub(super) fn is_haskell_function(&self, name: &str) -> bool {
        self.haskell_functions.contains(name) && !self.class_method_keys.contains_key(name)
    }

    /// Resolves `sym` under the alias `qualifier`, or `fallback` when that is not an alias.
    pub(super) fn lower_qualified(&self, qualifier: &str, fallback: &str, sym: &str) -> EvalExpr {
        let alias = [qualifier, fallback]
            .into_iter()
            .find(|alias| self.qualifiers.contains(*alias));
        let name = format!("{}::{sym}", alias.unwrap_or(qualifier));
        let function = self.functions.get(&name);
        // The type checker accepts any constructor in scope after an alias.
        if function.is_none() && alias.is_some() && sym.starts_with(char::is_uppercase) {
            return EvalExpr::Con(Rc::from(sym));
        }
        EvalExpr::Var {
            name: Rc::from(name),
            is_local: false,
            in_captured_module: false,
            global_target: function.map_or(EvalGlobalTarget::Missing, |&idx| {
                EvalGlobalTarget::FnIdx(idx)
            }),
        }
    }

    /// Resolves `root.rest`, unless `root` is a value rather than an alias.
    pub(super) fn lower_field_chain(&self, root: &str, rest: &[&str]) -> Option<EvalExpr> {
        let (sym, path) = rest.split_last()?;
        let qualifier = std::iter::once(root)
            .chain(path.iter().copied())
            .collect::<Vec<_>>()
            .join("::");
        let fallback = path.last().copied().unwrap_or(root);
        [qualifier.as_str(), fallback]
            .iter()
            .any(|alias| self.qualifiers.contains(*alias))
            .then(|| self.lower_qualified(&qualifier, fallback, sym))
    }
}

/// What a module gives to the modules that import it.
struct ModuleExports {
    functions: BTreeMap<String, usize>,
    ctors: BTreeMap<String, CtorDef>,
    /// The methods of its classes.
    methods: BTreeSet<String>,
}

/// The key of a constructor in [`Program::ctor_order`] when modules disagree on its position.
pub(super) fn module_ctor_key(module: Option<&str>, ctor: &str) -> String {
    format!("{}::{ctor}", module.unwrap_or_default())
}

fn group_equations<'a>(eqs: impl Iterator<Item = &'a FunEq>) -> BTreeMap<String, Vec<FunEq>> {
    let mut groups: BTreeMap<String, Vec<FunEq>> = BTreeMap::new();
    for eq in eqs {
        groups.entry(eq.name.clone()).or_default().push(eq.clone());
    }
    groups
}

fn top_level_equations(module: &Module) -> BTreeMap<String, Vec<FunEq>> {
    group_equations(module.decls.iter().filter_map(|decl| match &decl.node {
        Decl::FunEq(eq) => Some(eq),
        _ => None,
    }))
}

impl Program {
    pub(super) fn from_unit(unit: &EvalUnit) -> Self {
        if unit.imported.is_empty() {
            return Self::from_modules_with_entry_and_host(
                &unit.entry,
                &[],
                &[],
                &unit.entry_key,
                Some(&unit.class_sites),
            );
        }
        let modules = unit.reachable_modules();
        let mut program = Self::from_module(&Module::default());
        program.class_sites = Arc::clone(&unit.class_sites);
        program.classes = classes::ClassRuntime::new(Some(&unit.class_sites));
        program.haskell_names = Arc::clone(&unit.haskell_names);
        program.declare_modules(&modules);
        program.define_modules(&modules);
        if let Some(scope) = program.scopes.get(&unit.entry_key) {
            program.functions = top_level_equations(&unit.entry)
                .into_keys()
                .filter_map(|name| {
                    let function = Rc::clone(&program.fn_table[*scope.functions.get(&name)?]);
                    Some((name, function))
                })
                .collect();
            program.cached_top_env = scope.env.clone();
        }
        program
    }

    /// Records the names of `modules` and builds their scopes. Function bodies need the
    /// scopes, so [`Self::define_modules`] lowers them afterwards.
    fn declare_modules(&mut self, modules: &[&ImportedEvalModule]) {
        let mut exports: BTreeMap<&str, ModuleExports> = BTreeMap::new();
        let mut positions: Vec<(Option<String>, String, usize)> = self
            .ctor_order
            .iter()
            .map(|(ctor, &position)| (None, ctor.clone(), position))
            .collect();
        let mut fn_count = 0;
        for unit_module in modules {
            let key = unit_module.module_key.as_str();
            let own_functions: BTreeMap<String, usize> = top_level_equations(&unit_module.module)
                .into_keys()
                .zip(fn_count..)
                .collect();
            fn_count += own_functions.len();
            let mut own = ModuleExports {
                functions: own_functions,
                ctors: BTreeMap::new(),
                methods: BTreeSet::new(),
            };
            let mut exported = ModuleExports {
                functions: BTreeMap::new(),
                ctors: BTreeMap::new(),
                methods: BTreeSet::new(),
            };
            let mut std_unqualified = self.std_unqualified.clone();
            for decl in &unit_module.module.decls {
                self.declare(decl, key, &mut own, &mut exported, &mut std_unqualified);
            }
            positions.extend(unit_module.module.decls.iter().flat_map(|decl| {
                let ctors = match &decl.node {
                    Decl::Data { ctors, .. } => ctors.as_slice(),
                    _ => &[],
                };
                ctors
                    .iter()
                    .enumerate()
                    .map(|(position, c)| (Some(key.to_owned()), c.node.name.clone(), position))
            }));

            let mut scope = ModuleScope {
                functions: BTreeMap::new(),
                qualifiers: self
                    .haskell_names
                    .get(key)
                    .into_iter()
                    .flat_map(BTreeMap::keys)
                    .filter_map(|name| Some(name.rsplit_once("::")?.0.to_owned()))
                    .collect(),
                class_method_indices: BTreeMap::new(),
                class_method_keys: BTreeMap::new(),
                std_unqualified,
                haskell_functions: self
                    .haskell_names
                    .get(key)
                    .into_iter()
                    .flatten()
                    .filter(|(name, target)| !target.is_constructor && !name.contains("::"))
                    .map(|(name, _)| name.clone())
                    .collect(),
                env: Env::module_scope(BTreeMap::new(), key.to_owned()),
            };
            let mut ctors = BTreeMap::new();
            // A later import hides the names of an earlier one, and the module's own
            // definitions hide both, as in the type checker.
            for import in &unit_module.resolved_imports {
                let target = import.target_key.as_str();
                let Some(names) = exports.get(target) else {
                    continue;
                };
                scope.add(target, names);
                ctors.extend(names.ctors.clone());
                if import.qualified {
                    for alias in module_aliases(target) {
                        scope.functions.extend(
                            names
                                .functions
                                .iter()
                                .map(|(name, &idx)| (format!("{alias}::{name}"), idx)),
                        );
                        scope.qualifiers.insert(alias);
                    }
                }
            }
            scope.add(key, &own);
            ctors.extend(own.ctors);
            self.module_ctors.insert(key.to_owned(), ctors);
            self.scopes.insert(key.to_owned(), scope);
            exports.insert(key, exported);
        }
        self.ctor_order = ctor_positions(positions);
        self.class_method_indices = self.class_methods.keys().cloned().zip(0..).collect();
        for scope in self.scopes.values_mut() {
            scope.class_method_indices = self
                .class_method_indices
                .iter()
                .filter(|(name, _)| !name.contains("::"))
                .map(|(name, &idx)| (name.clone(), idx))
                .collect();
            for (name, key) in &scope.class_method_keys {
                let idx = self.class_method_indices[key.as_ref()];
                scope.class_method_indices.insert(name.clone(), idx);
            }
        }
    }

    /// Records the names of `decl`, a declaration of the module `key`.
    fn declare(
        &mut self,
        decl: &Spanned<Decl>,
        key: &str,
        own: &mut ModuleExports,
        exported: &mut ModuleExports,
        std_unqualified: &mut BTreeMap<String, (&'static str, usize)>,
    ) {
        let is_public = |vis: &VisibilitySpec| *vis != VisibilitySpec::Private;
        match &decl.node {
            Decl::Import {
                target: ImportTarget::ModulePath(segs),
                empty: false,
                ..
            } if segs.first().is_some_and(|s| s == "std") && segs.len() > 1 => {
                let name = segs[1..].join(".");
                if crate::stdlib::normalize_module_name(&name) == "Effect" {
                    register_std_effect_ops(&mut self.op_to_effect);
                }
                for export in crate::stdlib::module_exports(&name) {
                    std_unqualified
                        .entry(export.name.to_owned())
                        .or_insert((export.canonical, export.arity));
                }
            }
            Decl::TypeSig { vis, name, .. } if is_public(vis) => {
                if let Some(&idx) = own.functions.get(name) {
                    exported.functions.insert(name.clone(), idx);
                }
            }
            Decl::Data {
                vis,
                name,
                params,
                ctors,
                deriving,
                deriving_via,
                ..
            } => {
                for class in deriving {
                    match class.as_str() {
                        "Functor" => self.derived_functors.insert(name.clone()),
                        "Foldable" => self.derived_foldables.insert(name.clone()),
                        "Traversable" => self.derived_traversables.insert(name.clone()),
                        _ => false,
                    };
                }
                for clause in deriving_via {
                    if let Some(via) = type_expr_head_con(&clause.via.node) {
                        for class in &clause.classes {
                            self.derived_via
                                .insert((class.clone(), name.clone()), via.clone());
                        }
                    }
                }
                for ctor in data_ctor_defs(name, params, ctors, key) {
                    if is_public(vis) {
                        exported
                            .ctors
                            .insert(ctor.ctor_name.to_string(), ctor.clone());
                    }
                    own.ctors.insert(ctor.ctor_name.to_string(), ctor);
                }
            }
            Decl::Class {
                vis,
                params,
                methods,
                ..
            } => {
                let params: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
                for method in methods {
                    let ty = &method.node.ty.node;
                    self.class_methods.insert(
                        module_method_key(key, &method.node.name),
                        ClassMethodDispatch {
                            arity: count_type_arrows(ty),
                            dispatch_arg_pos: find_class_param_arg_pos(ty, &params),
                            instances: BTreeMap::new(),
                            default_fn: None,
                            builtin_canonical: None,
                        },
                    );
                    if is_public(vis) {
                        exported.methods.insert(method.node.name.clone());
                    }
                    own.methods.insert(method.node.name.clone());
                }
            }
            Decl::Effect { name, ops, .. } => {
                for op in ops {
                    let effects = self.op_to_effect.entry(op.node.name.clone()).or_default();
                    if !effects.contains(name) {
                        effects.push(name.clone());
                    }
                }
            }
            _ => {}
        }
    }

    /// Lowers the functions, class defaults, and instances of `modules`.
    fn define_modules(&mut self, modules: &[&ImportedEvalModule]) {
        for unit_module in modules {
            let key = unit_module.module_key.as_str();
            let decls = &unit_module.module.decls;
            let ctx = LowerCtx::for_module(self, Some(key));
            let env = self.scope_env(Some(key));
            let signatures: BTreeMap<&str, &TypeExpr> = decls
                .iter()
                .filter_map(|decl| match &decl.node {
                    Decl::TypeSig { name, ty, .. } => Some((name.as_str(), &ty.node)),
                    _ => None,
                })
                .collect();
            let functions: Vec<Rc<FnDef>> = top_level_equations(&unit_module.module)
                .into_iter()
                .map(|(name, eqs)| {
                    let sig = signatures.get(name.as_str()).copied();
                    top_fn_def(&name, eqs, sig, &ctx, env.clone())
                })
                .collect();

            let mut defaults = Vec::new();
            let mut instances = Vec::new();
            for decl in decls {
                match &decl.node {
                    Decl::Class {
                        defaults: bodies, ..
                    } => {
                        for (method, eqs) in group_equations(bodies.iter().map(|d| &d.node)) {
                            let method_key = module_method_key(key, &method);
                            let Some(dispatch) = self.class_methods.get(&method_key) else {
                                continue;
                            };
                            let arity = dispatch.arity;
                            let default = method_fn_def(method, arity, eqs, &ctx, env.clone());
                            defaults.push((method_key, default));
                        }
                    }
                    Decl::Instance { args, methods, .. } => {
                        let head = args
                            .first()
                            .and_then(|a| type_expr_head_name(&a.node))
                            .unwrap_or_default();
                        for (method, eqs) in group_equations(methods.iter().map(|m| &m.node)) {
                            let arity = eqs.first().map_or(0, |eq| eq.params.len());
                            let method_key = ctx.class_method_key(&method);
                            let name = format!("{method}@{head}");
                            let function = method_fn_def(name, arity, eqs, &ctx, env.clone());
                            instances.push((method_key, head.clone(), function));
                        }
                    }
                    _ => {}
                }
            }
            self.classes.define(key, decls, &ctx, env.as_ref());
            self.fn_table.extend(functions);
            for (method, default) in defaults {
                if let Some(dispatch) = self.class_methods.get_mut(&method) {
                    dispatch.default_fn = Some(default);
                }
            }
            for (method, head, function) in instances {
                if let Some(dispatch) = self.class_methods.get_mut(method.as_ref()) {
                    dispatch.add_instance(&head, function);
                }
            }
        }
        self.class_method_table = self
            .class_methods
            .iter()
            .map(|(name, dispatch)| (Rc::from(name.as_str()), dispatch.clone()))
            .collect();
    }

    fn scope(&self, module: Option<&str>) -> Option<&ModuleScope> {
        self.scopes.get(module?)
    }

    pub(super) fn scope_env(&self, module: Option<&str>) -> Option<Env> {
        self.scope(module).map(|scope| scope.env.clone())
    }

    /// The top-level function `name` of `module`.
    pub(super) fn module_function(&self, module: Option<&str>, name: &str) -> Option<Rc<FnDef>> {
        match self.scope(module) {
            Some(scope) => Some(Rc::clone(&self.fn_table[*scope.functions.get(name)?])),
            None => self.functions.get(name).cloned(),
        }
    }

    /// The failure of a test that evaluates `name` in a module where it is a Haskell name.
    pub(super) fn haskell_failure(&self, env: &Env, name: &str) -> Option<Box<Diagnostic>> {
        let names = self.haskell_names.get(env.defining_module()?)?;
        let HaskellName {
            qualified,
            is_constructor,
        } = names.get(name)?;
        let kind = if *is_constructor {
            "constructor"
        } else {
            "function"
        };
        Some(haskell_failure_of(kind, qualified))
    }
}

/// The failure of a test that calls `name`, the canonical name of a function of the standard
/// library, when it is a function of `std::Haskell` (Emet ADR 0153).
pub(super) fn std_haskell_failure(name: &str) -> Option<Box<Diagnostic>> {
    let function = name.strip_prefix("Haskell.")?;
    Some(haskell_failure_of(
        "function",
        &format!("std::Haskell::{function}"),
    ))
}

fn haskell_failure_of(kind: &str, qualified: &str) -> Box<Diagnostic> {
    let diagnostic = Machine::err(
        "E08007",
        format!("Haskell {kind} `{qualified}` cannot run in `emet test`"),
    )
    .with_help(
        "`emet test` uses the Emet evaluator, which cannot run Haskell code; test this function through a program built with `emet build`",
    );
    HASKELL_FAILURE.set(Some(diagnostic.clone()));
    Box::new(diagnostic)
}

impl ModuleScope {
    /// Adds the names of the module `key`.
    fn add(&mut self, key: &str, names: &ModuleExports) {
        self.functions.extend(names.functions.clone());
        for method in &names.methods {
            let method_key = Rc::from(module_method_key(key, method));
            self.class_method_keys.insert(method.clone(), method_key);
        }
    }
}

impl<'a> LowerCtx<'a> {
    /// The context of the expressions of `module`, or of the only module of `program`.
    pub(super) fn for_module(program: &'a Program, module: Option<&str>) -> Self {
        let base = Self::from_program(program);
        let Some((scope, key)) = program.scope(module).zip(module) else {
            return base;
        };
        Self {
            scope: Some(scope),
            class_sites: program.class_sites.get(key),
            fn_indices: &scope.functions,
            class_method_indices: &scope.class_method_indices,
            std_unqualified: &scope.std_unqualified,
            ..base
        }
    }
}

fn module_method_key(module: &str, method: &str) -> String {
    format!("{module}::{method}")
}

/// The aliases that an import of the module `key` gives it: its last segment, as written
/// and capitalized.
fn module_aliases(key: &str) -> BTreeSet<String> {
    let Some((_, last)) = key.rsplit_once("::") else {
        return BTreeSet::new();
    };
    let mut chars = last.chars();
    let capitalized = chars
        .next()
        .map(|first| format!("{}{}", first.to_ascii_uppercase(), chars.as_str()));
    std::iter::once(last.to_owned())
        .chain(capitalized)
        .collect()
}

/// Merges the positions of constructors in their types. A name whose positions differ
/// between modules gets one entry per module.
pub(super) fn ctor_positions(
    positions: Vec<(Option<String>, String, usize)>,
) -> BTreeMap<String, usize> {
    let mut by_name: BTreeMap<String, BTreeMap<Option<String>, usize>> = BTreeMap::new();
    for (module, ctor, position) in positions {
        by_name.entry(ctor).or_default().insert(module, position);
    }
    let mut order = BTreeMap::new();
    for (ctor, entries) in by_name {
        let mut found = entries.values();
        if let Some(&position) = found.next()
            && found.all(|other| *other == position)
        {
            order.insert(ctor, position);
        } else {
            for (module, position) in entries {
                order.insert(module_ctor_key(module.as_deref(), &ctor), position);
            }
        }
    }
    order
}

thread_local! {
    /// The unit this thread evaluated last and its program, without any test expression.
    static LAST_PROGRAM: RefCell<Option<(Arc<EvalUnit>, Rc<Program>)>> =
        const { RefCell::new(None) };
    /// The last evaluation of a Haskell name on this thread.
    static HASKELL_FAILURE: RefCell<Option<Diagnostic>> = const { RefCell::new(None) };
}

/// Drops the program that this thread keeps for its next test.
pub(crate) fn clear_unit_program() {
    LAST_PROGRAM.set(None);
}

/// Takes the failure of the last evaluation of a Haskell name on this thread. Generators
/// replace a failed evaluation with a default value, so their errors do not reach the test.
pub(crate) fn take_haskell_failure() -> Option<Diagnostic> {
    HASKELL_FAILURE.take()
}

fn unit_program(unit: &Arc<EvalUnit>) -> Rc<Program> {
    LAST_PROGRAM.with_borrow_mut(|last| {
        if let Some((cached, program)) = last
            && Arc::ptr_eq(cached, unit)
        {
            return Rc::clone(program);
        }
        let program = Rc::new(Program::from_unit(unit));
        *last = Some((Arc::clone(unit), Rc::clone(&program)));
        program
    })
}

/// Evaluates the `TestTree` binding `name` of the entry module.
#[allow(clippy::result_large_err)]
pub(crate) fn eval_unit_test_tree(
    unit: &Arc<EvalUnit>,
    name: &str,
    config: &EvalConfig,
) -> Result<((FrozenVal, TestTreeSites), EvalStats), Diagnostic> {
    eval_program_binding(&unit_program(unit), name, config, freeze_test_tree)
}

/// Invokes a [`FrozenVal`] callable of `unit`.
#[allow(clippy::result_large_err)]
pub(crate) fn invoke_unit_callable(
    unit: &Arc<EvalUnit>,
    callee: &FrozenVal,
    args: Vec<FrozenVal>,
    config: &EvalConfig,
    host: Option<&dyn HostEffectHandler>,
) -> Result<(FrozenVal, EvalStats), Diagnostic> {
    invoke_frozen_callable_with(
        &unit_program(unit),
        callee,
        args,
        config,
        host,
        freeze_runtime_val,
    )
}

/// Invokes a [`FrozenVal`] callable of `unit` that returns a `TestTree`.
#[allow(clippy::result_large_err)]
pub(crate) fn invoke_unit_test_tree(
    unit: &Arc<EvalUnit>,
    callee: &FrozenVal,
    args: Vec<FrozenVal>,
    config: &EvalConfig,
) -> Result<((FrozenVal, TestTreeSites), EvalStats), Diagnostic> {
    invoke_frozen_callable_with(
        &unit_program(unit),
        callee,
        args,
        config,
        None,
        freeze_test_tree,
    )
}

/// Evaluates a doctest expression with the names of the entry module and renders its value.
pub(crate) fn eval_unit_doctest(
    unit: &Arc<EvalUnit>,
    expr_src: &str,
    config: &EvalConfig,
) -> Result<(String, EvalStats), DiagnosticBag> {
    let expr = parse_repl_expr(expr_src)?;
    let eqs = top_level_equations(&expr)
        .remove(REPL_EXPR_NAME)
        .ok_or_else(DiagnosticBag::new)?;
    let program = unit_program(unit);
    let entry = Some(unit.entry_key.as_str());
    let ctx = LowerCtx {
        // The positions of the expression are not positions of the entry module.
        class_sites: None,
        ..LowerCtx::for_module(&program, entry)
    };
    let function = top_fn_def(REPL_EXPR_NAME, eqs, None, &ctx, program.scope_env(entry));
    eval_repl_fn(&program, function, config, None).map(|res| (res.rendered, res.stats))
}
