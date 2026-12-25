//! The classes of the standard library whose instances a program can write, without `Eq` and
//! `Ord`, and the bodies that the standard library writes for them (Emet ADR 0156).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::diagnostic::DiagnosticBag;
use crate::stdlib::{
    StdExportSig, embedded_stdlib_source, lookup_qualified, module_exports, parsed_stdlib_module,
    parsed_stdlib_modules,
};
use crate::syntax::{Decl, ImportItems, ImportTarget, Module, TypeExpr, parse_module};
use crate::type_table::{TypeId, TypeTable};
use crate::typesys::{
    CompileBoundary, ResolvedClassSites, check_module_for_lowering_with_boundary,
};

/// Before the name of a standard module in the keys of the lowerings. No module of a program
/// has such a key.
const MODULE_PREFIX: &str = "<std>::";

/// A module of the standard library with a default method or a constrained function that has
/// a body, and the types in it.
pub(crate) struct CheckedModule {
    pub(crate) name: &'static str,
    pub(crate) key: String,
    pub(crate) module: &'static Module,
    pub(crate) sites: ResolvedClassSites,
}

#[derive(Default)]
struct Names {
    classes: BTreeSet<&'static str>,
    /// The class and the name of each method, by its canonical name.
    methods: BTreeMap<&'static str, (&'static str, &'static str)>,
    /// The class and the name of the methods with a default body.
    defaults: BTreeSet<(&'static str, &'static str)>,
    /// The canonical names of the functions with a constraint and a body.
    functions: BTreeSet<&'static str>,
    /// The modules that have these bodies.
    modules: BTreeSet<&'static str>,
}

/// The module with the bodies of the builtin instances. No program can import it.
const INSTANCES: &str = "Instances";
const INSTANCES_SOURCE: &str = include_str!("../stdlib/Instances.emet");

/// Whether `boundary` checks the bodies of the builtin instances, which the environment has
/// already.
pub(crate) fn is_builtin_bodies(boundary: &CompileBoundary) -> bool {
    matches!(boundary, CompileBoundary::StdlibSelf { self_module } if self_module == INSTANCES)
}

/// The export whose body the function `function` of a standard module is.
pub(crate) fn exported_name(function: &str) -> &str {
    // `for` cannot start a definition.
    if function == "forBody" {
        "for"
    } else {
        function
    }
}

pub(crate) fn body_export(module: &str, function: &str) -> Option<StdExportSig> {
    lookup_qualified(module, exported_name(function))
}

fn names() -> &'static Names {
    static NAMES: OnceLock<Names> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = Names::default();
        let Ok(modules) = parsed_stdlib_modules() else {
            return names;
        };
        for (&module, parsed) in modules {
            for decl in &parsed.decls {
                let Decl::Class {
                    name,
                    methods,
                    defaults,
                    ..
                } = &decl.node
                else {
                    continue;
                };
                if matches!(name.as_str(), "Eq" | "Ord") {
                    continue;
                }
                names.classes.insert(name);
                for method in methods {
                    if let Some(export) = lookup_qualified(module, &method.node.name) {
                        let method = (name.as_str(), method.node.name.as_str());
                        names.methods.insert(export.canonical, method);
                    }
                }
                for default in defaults {
                    names.defaults.insert((name, &default.node.name));
                    names.modules.insert(module);
                }
            }
        }
        for (&module, parsed) in modules {
            for name in constrained_functions(parsed) {
                let uses_class = constraint_classes(parsed, name)
                    .iter()
                    .any(|class| names.classes.contains(class));
                if uses_class && let Some(export) = body_export(module, name) {
                    names.functions.insert(export.canonical);
                    names.modules.insert(module);
                }
            }
        }
        names
    })
}

/// The exports of the standard library that the imports of `module` name.
pub(crate) fn imported_exports(module: &Module) -> Vec<StdExportSig> {
    let mut exports = Vec::new();
    for decl in &module.decls {
        let Decl::Import {
            target: ImportTarget::ModulePath(segments),
            items,
            empty: false,
            ..
        } = &decl.node
        else {
            continue;
        };
        if segments.len() < 2 {
            continue;
        }
        let imported = module_exports(&segments[1..].join("."));
        exports.extend(imported.into_iter().filter(|export| match items {
            ImportItems::Module | ImportItems::All => true,
            ImportItems::Named(names) => names.iter().any(|name| name == export.name),
            ImportItems::Empty => false,
        }));
    }
    exports
}

/// The functions of `module` with a constraint and a body.
pub(crate) fn constrained_functions(module: &Module) -> impl Iterator<Item = &str> {
    let bodies: BTreeSet<&str> = module
        .decls
        .iter()
        .filter_map(|decl| match &decl.node {
            Decl::FunEq(eq) => Some(eq.name.as_str()),
            _ => None,
        })
        .collect();
    module
        .decls
        .iter()
        .filter_map(move |decl| match &decl.node {
            Decl::TypeSig { name, ty, .. }
                if matches!(ty.node, TypeExpr::Constrained { .. })
                    && bodies.contains(name.as_str()) =>
            {
                Some(name.as_str())
            }
            _ => None,
        })
}

fn constraint_classes<'a>(module: &'a Module, function: &str) -> Vec<&'a str> {
    module
        .decls
        .iter()
        .filter_map(|decl| match &decl.node {
            Decl::TypeSig { name, ty, .. } if name == function => match &ty.node {
                TypeExpr::Constrained { constraints, .. } => Some(constraints),
                _ => None,
            },
            _ => None,
        })
        .flatten()
        .map(|constraint| constraint.node.class_name.as_str())
        .collect()
}

pub(crate) fn is_class(class: &str) -> bool {
    names().classes.contains(class)
}

/// The class and the name of the method with the canonical name `canonical`.
pub(crate) fn method_of(canonical: &str) -> Option<(&'static str, &'static str)> {
    names().methods.get(canonical).copied()
}

/// The names of the methods of `class`.
pub(crate) fn methods_of(class: &str) -> impl Iterator<Item = &'static str> {
    names()
        .methods
        .values()
        .filter(move |(of, _)| *of == class)
        .map(|(_, method)| *method)
}

/// Whether the standard library writes a default body for `method`.
pub(crate) fn has_default(class: &str, method: &str) -> bool {
    names().defaults.contains(&(class, method))
}

/// Whether `canonical` is a function with a constraint and a body in the standard library.
pub(crate) fn has_body(canonical: &str) -> bool {
    names().functions.contains(canonical)
}

/// Whether the body of the function `canonical` uses functions that only the evaluator has, so a
/// target reports `canonical` itself.
pub(crate) fn is_evaluated_only(canonical: &str) -> bool {
    let module = canonical.split('.').next();
    has_body(canonical) && matches!(module, Some("Array" | "Effect" | "Mut" | "ST"))
}

pub(crate) fn is_module_key(key: &str) -> bool {
    key.starts_with(MODULE_PREFIX)
}

/// The modules with the bodies that a written instance can need, checked once in a process.
/// A module with an error is left out, so a reference that needs its bodies is rejected.
pub(crate) fn checked_modules() -> &'static [CheckedModule] {
    static MODULES: OnceLock<Vec<CheckedModule>> = OnceLock::new();
    MODULES.get_or_init(|| {
        names()
            .modules
            .iter()
            .filter_map(|&name| check(name).ok())
            .collect()
    })
}

/// The bodies of the builtin instances. `None` when they have an error.
pub(crate) fn checked_instances() -> Option<&'static CheckedModule> {
    static INSTANCES_MODULE: OnceLock<Option<CheckedModule>> = OnceLock::new();
    INSTANCES_MODULE
        .get_or_init(|| check_instances().ok())
        .as_ref()
}

fn check_instances() -> Result<CheckedModule, DiagnosticBag> {
    static PARSED: OnceLock<Option<Module>> = OnceLock::new();
    let mut bag = DiagnosticBag::new();
    let file = format!("std/{INSTANCES}.emet");
    let parsed = PARSED.get_or_init(|| parse_module(&file, INSTANCES_SOURCE, &mut bag));
    let Some(module) = parsed else {
        return Err(bag);
    };
    check_module(INSTANCES, module, INSTANCES_SOURCE)
}

fn check(name: &'static str) -> Result<CheckedModule, DiagnosticBag> {
    let (Some(module), Some(source)) = (parsed_stdlib_module(name), embedded_stdlib_source(name))
    else {
        return Err(DiagnosticBag::new());
    };
    check_module(name, module, source)
}

fn check_module(
    name: &'static str,
    module: &'static Module,
    source: &str,
) -> Result<CheckedModule, DiagnosticBag> {
    let mut bag = DiagnosticBag::new();
    let boundary = CompileBoundary::StdlibSelf {
        self_module: name.to_owned(),
    };
    let file = format!("std/{}.emet", name.replace('.', "/"));
    let sites =
        check_module_for_lowering_with_boundary(&file, source, module, &mut bag, None, &boundary);
    if bag.has_errors(false) {
        return Err(bag);
    }
    Ok(CheckedModule {
        name,
        key: format!("{MODULE_PREFIX}{name}"),
        module,
        sites,
    })
}

/// The message for a use of `method` with the instance of `class` for the type `ty`, which
/// does not write it.
pub(crate) fn lacking_method(class: &str, ty: &str, method: &str) -> String {
    format!("instance `{class} {ty}` does not define `{method}`, which has no default")
}

/// The operator that the body of the function `canonical` calculates with. The operators are
/// not methods, so they do not work on a type whose number classes a program writes.
pub(crate) fn operator_of(canonical: &str) -> Option<&'static str> {
    match canonical {
        "Num.subtract" => Some("-"),
        "Integral.lcm" => Some("*"),
        _ => None,
    }
}

/// The message for a use of the function `canonical`, which calculates with `operator`, on the
/// type `ty`, whose number classes the program writes.
pub(crate) fn lacking_operator(canonical: &str, operator: &str, ty: &str) -> String {
    let function = canonical.rsplit('.').next().unwrap_or(canonical);
    format!("`{function}` uses the operator `{operator}`, which does not work on `{ty}`")
}

/// The types `args` in a diagnostic, as the source writes them.
pub(crate) fn shown_types(types: &TypeTable, args: &[TypeId]) -> String {
    let shown: Vec<String> = args.iter().map(|&ty| types.show(ty)).collect();
    match shown.as_slice() {
        [one] => one
            .strip_prefix('(')
            .and_then(|inner| inner.strip_suffix(')'))
            .filter(|inner| !inner.is_empty() && !inner.contains(", "))
            .unwrap_or(one)
            .to_owned(),
        _ => shown.join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typesys::{prelude_constraints, signature_constraints};

    /// The table of `builtin.emet` escapes the characters that the evaluator, with the
    /// formatting of Rust, escapes. Another version of Rust can change them.
    #[test]
    fn adr0156_i4_escaped_characters_agree_with_rust() {
        let source = include_str!("../stdlib/builtin.emet");
        let start = source.find("\ngaps = \"").expect("the table") + "\ngaps = \"".len();
        let table = &source[start..];
        let table = &table[..table.find('"').expect("the end of the table")];
        let mut changes = Vec::new();
        let (mut at, mut high) = (127, 0);
        for byte in table.bytes() {
            let digit = u32::from(byte) - 35;
            if digit > 27 {
                high = 28 * high + digit - 28;
            } else {
                at += 28 * high + digit;
                changes.push(at);
                high = 0;
            }
        }
        for c in '\u{7f}'..=char::MAX {
            let is_printed = changes.partition_point(|&at| at <= u32::from(c)) % 2 == 0;
            let is_escaped = format!("{:?}", c.to_string()).contains("\\u{");
            assert_ne!(is_printed, is_escaped, "{:x}", u32::from(c));
        }
    }

    /// The names of the type variables decide the evidence of a copy, so the signature that
    /// a reference uses and the one that the body has must agree.
    #[test]
    fn adr0156_i2_standard_bodies_are_checked() {
        for &name in &names().modules {
            let checked = check(name).unwrap_or_else(|bag| panic!("{name}: {:?}", bag.resolve()));
            for function in constrained_functions(checked.module) {
                let Some(export) = body_export(name, function) else {
                    continue;
                };
                if has_body(export.canonical) {
                    let written = checked
                        .module
                        .decls
                        .iter()
                        .find_map(|decl| match &decl.node {
                            Decl::TypeSig { name, ty, .. } if name == function => Some(&ty.node),
                            _ => None,
                        });
                    let written = written.expect("the signature of the function");
                    assert_eq!(
                        signature_constraints(None, export.signature),
                        signature_constraints(Some(written), ""),
                        "{name}.{function}"
                    );
                }
            }
        }
        assert!(!names().modules.is_empty());
    }

    #[test]
    fn adr0156_i2_default_methods_have_the_same_variables() {
        for &(class, method) in &names().defaults {
            let (canonical, _) = names()
                .methods
                .iter()
                .find(|(_, found)| **found == (class, method))
                .expect("the method");
            let module = canonical.split('.').next().expect("a module");
            let export = lookup_qualified(module, method).expect("the export");
            let module = parsed_stdlib_module(module).expect("the module");
            let written = module.decls.iter().find_map(|decl| match &decl.node {
                Decl::Class {
                    name,
                    params,
                    methods,
                    ..
                } if name == class => {
                    let method = methods.iter().find(|m| m.node.name == method)?;
                    let own = signature_constraints(Some(&method.node.ty.node), "");
                    Some((params[0].name.clone(), own))
                }
                _ => None,
            });
            let (param, own) = written.expect("the declaration");
            let qualified = signature_constraints(None, export.signature);
            assert_eq!(
                qualified[0].args,
                [crate::typesys::Ty::Var(param)],
                "{method}"
            );
            assert_eq!(qualified[1..], own, "{method}");
            assert_eq!(prelude_constraints(method), Some(qualified), "{method}");
        }
    }

    /// Each body is for an instance that the type checker has, with the same context.
    #[test]
    fn adr0156_i2_builtin_bodies_are_checked() {
        let checked = check_instances().unwrap_or_else(|bag| panic!("{:?}", bag.resolve()));
        let builtin = crate::typesys::builtin_instances();
        let mut types = TypeTable::default();
        for instance in checked.sites.declared.instances.values() {
            let head: Vec<_> = instance.head.iter().map(|ty| types.intern(ty)).collect();
            let shown = format!("{} {}", instance.class, shown_types(&types, &head));
            let found = builtin.iter().find(|other| {
                let other_head: Vec<_> = other.head.iter().map(|ty| types.intern(ty)).collect();
                other.class == instance.class && other_head == head
            });
            // The instances of the types that a program imports are not in this environment.
            if let Some(found) = found {
                assert_eq!(found.context, instance.context, "{shown}");
            } else {
                let imported = ["Array", "Down", "Identity", "Kleisli", "NonEmpty", "Tree"];
                assert!(imported.iter().any(|name| shown.contains(name)), "{shown}");
            }
        }
        assert!(checked.sites.declared.instances.len() > 40);
    }

    #[test]
    fn adr0156_i2_default_methods() {
        for (class, method) in [
            ("Monoid", "mconcat"),
            ("Functor", "mapConst"),
            ("Enum", "succ"),
            ("Enum", "pred"),
            ("Foldable", "foldMap"),
            ("Foldable", "foldl'"),
        ] {
            assert!(has_default(class, method), "{class}.{method}");
        }
        assert!(!has_default("Foldable", "foldr"));
        assert_eq!(names().classes.len(), 33);
        assert_eq!(method_of("show"), Some(("Show", "show")));
    }
}
