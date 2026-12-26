//! Rejects references to standard library functions that a native or Wasm target cannot run
//! (Emet ADR 0157).
//!
//! A function is supported when no builtin that the code generator lacks remains after the
//! lowering, so there is no list of functions to maintain.

use std::collections::{BTreeMap, BTreeSet};

use super::exact_int::{EXACT_BUILTINS, builtin_function_name};
use super::float_lowering::has_rational;
use super::mcore::StdReference;
use super::mcore_ir::{FrontendCoreModule, FrontendExpr, exact_function_name, expr_any, free_vars};
use crate::diagnostic::{ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, Span};

const CODE_UNSUPPORTED_FUNCTION: DiagnosticCode = DiagnosticCode::from_static("E09008");
/// A function on `Float` or `Double` that needs a rational number (Emet ADR 0146).
const CODE_UNSUPPORTED_RAT: DiagnosticCode = DiagnosticCode::from_static("E09002");

/// Ends the name of a builtin that would call the methods of an instance that the program
/// writes. No target supports it (Emet ADR 0156).
pub(super) const WRITTEN: &str = "@written";

pub(super) fn is_supported(name: &str, arity: usize) -> bool {
    mimoid::builtins::is_backend_builtin(name, arity) || EXACT_BUILTINS.contains(&(name, arity))
}

/// The functions and the unsupported builtins that one function refers to.
#[derive(Default)]
struct Uses {
    funcs: BTreeSet<String>,
    unsupported: BTreeSet<String>,
}

struct CallGraph {
    uses: BTreeMap<String, Uses>,
}

impl CallGraph {
    fn new(module: &FrontendCoreModule) -> Self {
        let defined: BTreeSet<&str> = module.funcs.iter().map(|f| f.name.as_str()).collect();
        let arities: BTreeMap<&str, usize> = module
            .builtins
            .iter()
            .map(|b| (b.name.as_str(), b.arity))
            .collect();
        let uses = module
            .funcs
            .iter()
            .map(|f| {
                let uses = std::cell::RefCell::new(Uses::default());
                expr_any(&f.body, &|e| {
                    let mut uses = uses.borrow_mut();
                    match e {
                        FrontendExpr::BuiltinCall { name, args } => {
                            if !is_supported(name, args.len()) {
                                uses.unsupported.insert(name.clone());
                            }
                        }
                        FrontendExpr::App { func, .. } | FrontendExpr::Closure { func, .. } => {
                            if defined.contains(func.as_str()) {
                                uses.funcs.insert(func.clone());
                            } else if let Some(arity) = arities.get(func.as_str())
                                && !is_supported(func, *arity)
                            {
                                uses.unsupported.insert(func.clone());
                            }
                        }
                        _ => {}
                    }
                    false
                });
                let mut uses = uses.into_inner();
                let vars = free_vars(f).into_iter();
                uses.funcs
                    .extend(vars.filter(|v| defined.contains(v)).map(str::to_owned));
                (f.name.clone(), uses)
            })
            .collect();
        Self { uses }
    }

    /// `roots` and every function that they reach.
    fn reachable<'a>(&'a self, roots: impl Iterator<Item = &'a str>) -> BTreeSet<&'a str> {
        let mut seen = BTreeSet::new();
        let mut pending: Vec<&str> = roots.collect();
        while let Some(name) = pending.pop() {
            if let Some(uses) = self.uses.get(name)
                && seen.insert(name)
            {
                pending.extend(uses.funcs.iter().map(String::as_str));
            }
        }
        seen
    }

    fn unsupported_from<'a>(&'a self, roots: &BTreeSet<&'a str>) -> BTreeSet<&'a str> {
        roots
            .iter()
            .flat_map(|name| &self.uses[*name].unsupported)
            .map(String::as_str)
            .collect()
    }
}

/// Whether every host effect reached from an executable entry has a WASI implementation.
/// Unrecognized operations keep the caller-supplied `golem_host` contract.
pub(super) fn entry_uses_only_wasi_host_effects(module: &FrontendCoreModule) -> bool {
    if module.host_effects.is_empty() {
        return module.funcs.iter().any(|f| f.name == "main");
    }
    const WASI_OPS: &[(&str, usize)] = &[
        ("rt_putstr", 1),
        ("rt_hput_bytes", 3),
        ("rt_hget_some_into", 3),
        ("rt_hclose", 1),
        ("rt_hcheck", 2),
        ("rt_hwait", 2),
        ("rt_handle_encoding", 1),
        ("rt_handle_set_encoding", 2),
        ("rt_arg_into", 3),
        ("rt_env_into", 3),
        ("rt_thread_delay", 1),
    ];
    let unsupported = |eff: &Option<String>, op: &str| {
        let Some(he) = module
            .host_effects
            .iter()
            .find(|he| he.eff.as_ref() == eff.as_ref() && he.op == op)
        else {
            return true;
        };
        let import_module = he.import_module.as_deref().unwrap_or("golem_host");
        let import_name = he.import_name.as_deref().unwrap_or(op);
        import_module == "golem_host"
            && (he.metered || !WASI_OPS.contains(&(import_name, he.params.len())))
    };
    let graph = CallGraph::new(module);
    let functions: BTreeMap<&str, _> = module.funcs.iter().map(|f| (f.name.as_str(), f)).collect();
    functions.contains_key("main")
        && graph
            .reachable(
                module
                    .funcs
                    .iter()
                    .filter(|f| f.is_pub || f.name == "main")
                    .map(|f| f.name.as_str()),
            )
            .into_iter()
            .all(|name| {
                functions.get(name).is_some_and(|f| {
                    !expr_any(&f.body, &|expr| match expr {
                        FrontendExpr::HostCall { eff, op, .. } => unsupported(eff, op),
                        FrontendExpr::Perform { eff, op, .. }
                            if module
                                .host_effects
                                .iter()
                                .any(|he| he.op == *op && he.eff.as_ref() == eff.as_ref()) =>
                        {
                            unsupported(eff, op)
                        }
                        _ => false,
                    })
                })
            })
}

/// Reports every reference of the user, reachable from an entry of `module`, to a function
/// that the code generator cannot run. Otherwise removes the unreachable functions that use
/// such a function, which the code generator would reject, and returns whether it removed any.
pub(crate) fn check_backend_support(
    module: &mut FrontendCoreModule,
    references: &[StdReference],
) -> Result<bool, DiagnosticBag> {
    let graph = CallGraph::new(module);
    let reachable = graph.reachable(
        module
            .funcs
            .iter()
            .filter(|f| f.is_pub || f.name == "main")
            .map(|f| f.name.as_str()),
    );
    let missing = graph.unsupported_from(&reachable);
    if missing.is_empty() {
        let removed: BTreeSet<String> = graph
            .uses
            .keys()
            .map(String::as_str)
            .filter(|name| !reachable.contains(name))
            .filter(|name| {
                let from = graph.reachable(std::iter::once(*name));
                !graph.unsupported_from(&from).is_empty()
            })
            .map(str::to_owned)
            .collect();
        module.funcs.retain(|f| !removed.contains(&f.name));
        module.cafs.retain(|caf| !removed.contains(&caf.func));
        return Ok(!removed.is_empty());
    }

    let mut found: BTreeMap<(String, usize, usize, String), (&StdReference, DiagnosticCode)> =
        BTreeMap::new();
    for reference in references {
        // The body of a public function with integers has its own function.
        let exact = exact_function_name(&reference.caller);
        let Some((caller, uses)) = [&exact, &reference.caller]
            .into_iter()
            .find_map(|name| graph.uses.get_key_value(name))
        else {
            continue;
        };
        if !reachable.contains(caller.as_str()) {
            continue;
        }
        let names: BTreeSet<&str> = if uses.unsupported.contains(&reference.callee) {
            BTreeSet::from([reference.callee.as_str()])
        } else {
            // A builtin with integers is a value through a function that converts them
            // (Emet ADR 0144).
            let converts = builtin_function_name(&reference.callee);
            let Some(callee) = [&reference.callee, &converts]
                .into_iter()
                .find_map(|name| uses.funcs.get(name))
            else {
                continue;
            };
            graph.unsupported_from(&graph.reachable(std::iter::once(callee.as_str())))
        };
        let file = reference
            .span
            .as_ref()
            .map_or(reference.module_id.as_str(), |s| s.file.as_str());
        // A method shows the instance that the target lacks (Emet ADR 0156).
        let shown: BTreeSet<String> = match &reference.method {
            Some((method, ty)) if !names.is_empty() => {
                BTreeSet::from([format!("`{method}` for `{ty}`")])
            }
            _ => names.iter().map(|name| quoted(name)).collect(),
        };
        let code = code(names.iter().copied());
        for name in shown {
            found
                .entry((
                    file.to_owned(),
                    reference.range.start,
                    reference.range.end,
                    name,
                ))
                .or_insert((reference, code));
        }
    }

    let mut bag = DiagnosticBag::new();
    let no_span = || Span::new("<mcore-ir>", 1, 1, ByteRange::new(0, 0));
    for ((_, _, _, name), (reference, code)) in &found {
        bag.push(unsupported(
            *code,
            name,
            reference.span.clone().unwrap_or_else(no_span),
        ));
    }
    if found.is_empty() {
        // Code that the user did not write, such as an imported Haskell function.
        for name in missing {
            bag.push(unsupported(code([name]), &quoted(name), no_span()));
        }
    }
    Err(bag)
}

/// `name` in a message, without the end that marks a use of a written instance. The end that
/// chooses the function for a floating-point type becomes `for` and the type.
fn quoted(name: &str) -> String {
    let name = name.split('@').next().unwrap_or(name);
    match name.rsplit_once("::") {
        Some((function, ty @ ("Float" | "Double"))) => format!("`{function}` for `{ty}`"),
        _ => format!("`{name}`"),
    }
}

/// The code for the unsupported functions `names`.
fn code<'a>(names: impl IntoIterator<Item = &'a str>) -> DiagnosticCode {
    if names.into_iter().any(has_rational) {
        CODE_UNSUPPORTED_RAT
    } else {
        CODE_UNSUPPORTED_FUNCTION
    }
}

/// The diagnostic for `what`, which has the marks around its names.
fn unsupported(code: DiagnosticCode, what: &str, span: Span) -> Diagnostic {
    Diagnostic::error(
        code,
        span,
        format!("{what} is not supported on this target"),
    )
}
