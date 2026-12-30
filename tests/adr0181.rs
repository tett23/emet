use emet::check::check_module;
use emet::diagnostic::{DiagnosticBag, Severity};
use emet::syntax::parse_module;

fn errors(source: &str) -> Vec<String> {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0181.emet", source, &mut bag) {
        check_module("adr0181.emet", source, &module, &mut bag);
    }
    bag.resolve()
        .into_iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| format!("{}: {}", d.code(), d.message()))
        .collect()
}

#[test]
fn adr0181_i1_omitted_body_row_propagates_callee_effect() {
    let source = "\
effect Count { tick :: Unit -> Int }

count :: Unit -> <Count> Int
count () = perform tick ()

forward :: Unit -> Int
forward () = count ()

pub main :: Int
main = handle forward () with { tick () -> resume 7 }
";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn adr0181_i2_unhandled_inferred_effect_is_rejected() {
    let source = "\
effect Count { tick :: Unit -> Int }

count :: Unit -> <Count> Int
count () = perform tick ()

pub main :: Int
main = count ()
";
    let found = errors(source);
    assert!(
        found.iter().any(|error| error.starts_with("E04001")),
        "{found:?}"
    );
}

#[test]
fn adr0181_i1_i4_internal_callee_change_changes_inferred_row() {
    for (callee, expected) in [("count ()", "Count"), ("other ()", "Other")] {
        let source = format!(
            "\
effect Count {{ tick :: Unit -> Int }}
effect Other {{ tock :: Unit -> Int }}
count :: Unit -> <Count> Int
count () = perform tick ()
other :: Unit -> <Other> Int
other () = perform tock ()
forward :: Unit -> Int
forward () = {callee}
"
        );
        let mut bag = DiagnosticBag::new();
        let module = parse_module("adr0181.emet", &source, &mut bag).expect("module");
        let artifacts =
            emet::typesys::check_module_with_artifacts("adr0181.emet", &source, &module, &mut bag);
        let found: Vec<_> = bag
            .resolve()
            .into_iter()
            .filter(|d| d.severity() == Severity::Error)
            .collect();
        assert!(found.is_empty(), "{found:?}");
        let ty = artifacts.top_level_schemes["forward"].ty.to_string();
        assert!(ty.contains(expected), "{ty}");
        let hover = emet::typesys::format_scheme_for_hover(&artifacts.top_level_schemes["forward"]);
        assert!(hover.contains(expected), "{hover}");
    }
}

#[test]
fn adr0181_i2_explicit_pure_row_rejects_callee_effect() {
    let source = "\
effect Count { tick :: Unit -> Int }
count :: Unit -> <Count> Int
count () = perform tick ()
forward :: Unit -> <> Int
forward () = count ()
";
    let found = errors(source);
    assert!(
        found.iter().any(|error| error.starts_with("E04001")),
        "{found:?}"
    );
}

#[test]
fn adr0181_i1_forward_reference_propagates_effect() {
    let source = "\
effect Count { tick :: Unit -> Int }
forward :: Unit -> Int
forward () = count ()
count :: Unit -> <Count> Int
count () = perform tick ()
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0181.emet", source, &mut bag).expect("module");
    let artifacts =
        emet::typesys::check_module_with_artifacts("adr0181.emet", source, &module, &mut bag);
    let found: Vec<_> = bag
        .resolve()
        .into_iter()
        .filter(|d| d.severity() == Severity::Error)
        .collect();
    assert!(found.is_empty(), "{found:?}");
    assert!(
        artifacts.top_level_schemes["forward"]
            .ty
            .to_string()
            .contains("Count")
    );
}

#[test]
fn adr0181_i1_local_signature_omits_composed_effect() {
    let source = "\
effect Count { tick :: Unit -> Int }
count :: Unit -> <Count> Int
count () = perform tick ()
forward :: Unit -> Int
forward () = local () where {
  local :: Unit -> Int
  local () = count ()
}
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0181.emet", source, &mut bag).expect("module");
    let artifacts =
        emet::typesys::check_module_with_artifacts("adr0181.emet", source, &module, &mut bag);
    let found: Vec<_> = bag
        .resolve()
        .into_iter()
        .filter(|d| d.severity() == Severity::Error)
        .collect();
    assert!(found.is_empty(), "{found:?}");
    assert!(
        artifacts.top_level_schemes["forward"]
            .ty
            .to_string()
            .contains("Count")
    );
}

#[test]
fn adr0181_i1_two_callee_effects_compose_before_outer_handlers() {
    let source = "\
effect A { tick :: Unit -> Int }
effect B { tock :: Unit -> Int }
a :: Unit -> <A> Int
a () = perform tick ()
b :: Unit -> <B> Int
b () = perform tock ()
forward :: Unit -> Int
forward () = a () + b ()
pub main :: Int
main = handle (handle forward () with { tick () -> resume 2 }) with { tock () -> resume 3 }
";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn adr0181_i1_omitted_row_propagates_host_effect() {
    let source = "\
readFile :: String -> String
readFile path = perform File.read path
";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn adr0181_i4_imported_inferred_row_reaches_caller() {
    use emet::embed::MemorySourceProvider;
    use emet::typesys::check_project_with_provider;
    use std::collections::BTreeMap;
    use std::path::Path;

    let files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"effect_inference\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        (
            "src/inner.emet".to_owned(),
            "\
pub effect Count { tick :: Unit -> Int }
pub count :: Unit -> Int
count () = perform tick ()
"
            .to_owned(),
        ),
        (
            "src/main.emet".to_owned(),
            "\
import package::inner::*
pub main :: Int
main = handle count () with { tick () -> resume 7 }
"
            .to_owned(),
        ),
    ]);
    let provider = MemorySourceProvider::from_files(files).expect("virtual project");
    let bag = check_project_with_provider(Path::new(""), &provider);
    let found: Vec<_> = bag
        .resolve()
        .into_iter()
        .filter(|d| d.severity() == Severity::Error)
        .collect();
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn adr0181_i3_nested_omitted_arrow_remains_pure() {
    let source = "\
effect Count { tick :: Unit -> Int }
count :: Unit -> <Count> Int
count () = perform tick ()
apply :: (Unit -> Int) -> Int
apply f = f ()
pub main :: Int
main = apply count
";
    let found = errors(source);
    assert!(
        !found.is_empty(),
        "effectful function matched a pure callback type"
    );
}

#[test]
fn adr0181_i1_i3_higher_order_row_remains_polymorphic() {
    let source = "\
effect Count { tick :: Unit -> Int }
count :: Unit -> <Count> Int
count () = perform tick ()
apply :: (Unit -> <|e> Int) -> Int
apply callback = callback ()
pub main :: Int
main = handle apply count with { tick () -> resume 7 }
";
    let found = errors(source);
    assert!(found.is_empty(), "{found:?}");
}
