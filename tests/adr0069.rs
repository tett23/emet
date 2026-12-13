//! ADR 0069: bare effects do not satisfy type-variable arguments.

use emet::check::check_module;
use emet::diagnostic::{Diagnostic, DiagnosticBag, DiagnosticCode, Severity};
use emet::explain::DiagnosticRegistry;
use emet::syntax::parse_module;

const STATE: &str = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

";

fn check_source(src: &str) -> Vec<Diagnostic> {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("t.emet", src, &mut bag) {
        check_module("t.emet", src, &module, &mut bag);
    }
    let diags = bag.resolve();
    let registry = DiagnosticRegistry::builtin();
    diags.iter().for_each(|d| {
        assert!(
            registry.get(d.code()).is_some(),
            "diagnostic code {} must be registered",
            d.code()
        )
    });
    diags
}

fn has_code(diags: &[Diagnostic], code: &'static str) -> bool {
    let target = DiagnosticCode::from_static(code);
    diags.iter().any(|d| d.code() == target)
}

fn assert_ok(label: &str, src: &str) {
    let diags = check_source(src);
    assert!(
        diags.iter().all(|d| d.severity() != Severity::Error),
        "{label}: expected no errors, got {diags:?}"
    );
}

fn with_state(body: &str) -> String {
    format!("{STATE}{body}")
}

#[test]
fn adr0069_i1_bare_effect_rejects_type_variable_argument() {
    let src = with_state(
        "get2 :: Unit -> <State s> s\nget2 () = perform get ()\n\nf :: Unit -> <State> Int\nf () = get2 ()\n",
    );
    let diags = check_source(&src);
    assert!(
        has_code(&diags, "E04001"),
        "expected E04001 for `<State s>` called from `<State>`, got {diags:?}"
    );
    assert!(
        has_code(&diags, "E02110"),
        "expected E02110 for the bare `<State>` row, got {diags:?}"
    );
}

#[test]
fn adr0069_i2_bare_file_satisfies_dependent_argument() {
    assert_ok(
        "dependent argument under a bare caller",
        "g :: (path :: String) -> <File path> String\ng path = File.read path\n\nf :: String -> <File> String\nf p = g p\n",
    );
}

#[test]
fn adr0069_i3_bare_file_satisfies_literal_argument() {
    assert_ok(
        "literal argument under a bare caller",
        "g :: String -> <File \"a\"> String\ng _ = File.read \"a\"\n\nf :: String -> <File> String\nf p = g p\n",
    );
}

#[test]
fn adr0069_i4_type_arguments_compare_by_unification() {
    assert_ok(
        "type variable unifies with a type argument",
        &with_state(
            "get2 :: Unit -> <State s> s\nget2 () = perform get ()\n\nf :: Unit -> <State Int> Int\nf () = get2 ()\n",
        ),
    );
    let mismatch = with_state(
        "getInt :: Unit -> <State Int> Int\ngetInt () = perform get ()\n\nf :: Unit -> <State String> Int\nf () = getInt ()\n",
    );
    let diags = check_source(&mismatch);
    assert!(
        has_code(&diags, "E04001"),
        "expected E04001 for `<State Int>` called from `<State String>`, got {diags:?}"
    );
}
