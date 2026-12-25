//! The boundary in which the tests that record types check each file of the repository.

use emet::typesys::CompileBoundary;

/// Only the modules of the standard library can import `std::builtin` (Emet ADR 0156). `rel`
/// is the path of the file from the root of the repository.
pub fn boundary_of(rel: &str, src: &str) -> CompileBoundary {
    match rel.strip_prefix("stdlib/") {
        Some(name) if src.contains("import std::builtin") => CompileBoundary::StdlibSelf {
            self_module: name.trim_end_matches(".emet").replace('/', "."),
        },
        _ => CompileBoundary::Standard,
    }
}
