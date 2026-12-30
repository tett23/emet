//! The program and the names that a loaded project keeps between its calls (Emet ADR 0183).

use super::*;
use crate::embed::EmbedEngine;

fn project(main: String) -> crate::embed::LoadedProgram {
    let files = BTreeMap::from([
        (
            "emet.toml".to_owned(),
            "[package]\nname = \"kept\"\nversion = \"0.1.0\"\n".to_owned(),
        ),
        ("src/main.emet".to_owned(), main),
    ]);
    EmbedEngine::new()
        .load_memory_project(&files)
        .unwrap_or_else(|bag| panic!("{:?}", bag.resolve()))
}

const LAZY_LISTS: &str = "\
nats :: Int -> List Int
nats n = n : lazy (nats (n + 1))

pub value :: Bool
value = (1 : lazy [2, 3]) == [1, 2, 3]

pub failing :: Bool
failing = (1 : lazy [div 1 0]) == [1, 2]

pub endless :: Bool
endless = nats 0 == nats 0
";

/// A call that gives a value, one that ends with a diagnostic, and one that stops at any step
/// limit leave no thunk in the variable of the thread.
#[test]
fn adr0183_a5_calls_leave_no_pending_lazy_list() {
    let mut diagnostics = DiagnosticBag::new();
    let module = parse_module("lazy-lists.emet", LAZY_LISTS, &mut diagnostics)
        .unwrap_or_else(|| panic!("{:?}", diagnostics.resolve()));
    let program = Program::from_module(&module);
    let left = |name: &str, step_limit| {
        let config = EvalConfig {
            step_limit,
            ..EvalConfig::default()
        };
        let outcome = eval_program_function(&program, name, vec![], &config, None);
        (outcome.is_ok(), take_pending_lazy_list().is_some())
    };
    assert_eq!(left("value", 10_000), (true, false));
    assert_eq!(left("failing", 10_000), (false, false));
    for name in ["value", "failing", "endless"] {
        for step_limit in 0..300 {
            assert!(!left(name, step_limit).1, "{name}, limit {step_limit}");
        }
    }
}

/// A program is put back without a thunk that the thread could keep.
#[test]
fn adr0183_a5_putting_a_program_back_empties_the_pending_lazy_list() {
    let mut diagnostics = DiagnosticBag::new();
    let module = parse_module("lazy-lists.emet", LAZY_LISTS, &mut diagnostics)
        .unwrap_or_else(|| panic!("{:?}", diagnostics.resolve()));
    let program = Program::from_module(&module);
    note_pending_lazy_list(ResolvedThunk::lazy(
        EvalExprRef::new(EvalExpr::Unit),
        program.cached_top_env.clone(),
    ));
    assert!(has_pending_lazy_list());
    let kept = KeptProgram::default();
    kept.put_back(Box::new(program));
    assert!(!has_pending_lazy_list());
    assert!(kept.take().is_some());
}

/// 100 new names in each of 1,000 versions of a source keep at most 16 MB.
#[test]
fn adr0183_a4_names_of_a_reloaded_source_stay_small() {
    let before = name::kept();
    for version in 0..1_000 {
        let types: String = (0..50)
            .map(|at| format!("data T{version}x{at} = C{version}x{at}\n"))
            .collect();
        let program = project(format!("{types}\npub main :: Int\nmain = 1\n"));
        program
            .call_function("main", vec![])
            .unwrap_or_else(|bag| panic!("{:?}", bag.resolve()));
    }
    let after = name::kept();
    assert!(after.count - before.count >= 100_000, "{after:?}");
    assert!(after.bytes - before.bytes <= 16 << 20, "{after:?}");
    println!("{before:?} to {after:?}");
}

/// A name that is no builtin gives the diagnostic of the version before the ADR, 03351bf.
#[test]
fn adr0183_i6_an_unknown_builtin_gives_the_same_diagnostic() {
    let mut diagnostics = DiagnosticBag::new();
    let module = parse_module("lazy-lists.emet", LAZY_LISTS, &mut diagnostics)
        .unwrap_or_else(|| panic!("{:?}", diagnostics.resolve()));
    let program = Program::from_module(&module);
    let config = EvalConfig::default();
    let mut machine = Machine::new(&program, &config, None);
    for name in ["Main.other", "Maybe.bind2", "maybe.bind"] {
        let error = machine
            .eval_builtin_fn(name, &[RuntimeVal::Unit])
            .expect_err(name);
        assert_eq!(error.code().as_str(), "E02101");
        assert_eq!(error.message(), format!("invalid builtin call `{name}`"));
    }
}
