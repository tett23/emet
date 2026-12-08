//! Static checker for Emet core syntax, `where` scoping, signatures,
//! Golem exclusions, record fields, `Nat <: Int <: Rat` types, kind checking,
//! type classes, GADTs, refinements, `assume`, and pattern exhaustiveness.

use std::path::Path;

use crate::diagnostic::DiagnosticBag;
use crate::syntax::Module;

/// Runs all ADR 0001 + ADR 0003 static checks on a parsed [`Module`].
pub fn check_module(file: &str, source: &str, module: &Module, bag: &mut DiagnosticBag) {
    crate::typesys::check_module_full(file, source, module, bag);
}

/// Resolves and statically checks all modules in an `emet.toml` project directory.
#[must_use]
pub fn check_project_dir(dir: &Path) -> DiagnosticBag {
    crate::typesys::check_project_dir(dir)
}
