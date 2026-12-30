//! Emet ADR 0077: the row kind and row-parameterized types.
//!
//! I6, I7 and I12 are unit tests of `src/typesys.rs`, since they read the results of
//! unification. A4 (the specification and the READMEs) is checked by hand, and A5 (the LSP
//! budget) by `bin/budget-check`.

#[path = "support/stdlib_boundary.rs"]
mod stdlib_boundary;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use emet::compiler::{BuildConfig, compile_and_run_compiled, compile_module_to_artifacts};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::numeric::BigInt;
use emet::syntax::{Decl, TypeExpr, parse_module};
use emet::typesys::{
    Kind, check_module_with_artifacts, check_module_with_boundary, format_scheme_for_hover,
};
use stdlib_boundary::boundary_of;
use wasmtime::wasmtime;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .iter()
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

/// The diagnostics of parsing and type checking `src`.
fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0077.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0077.emet", src, &module, &mut bag);
    }
    bag
}

/// The error codes of `src`.
fn errors(src: &str) -> Vec<String> {
    check(src)
        .resolve()
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

#[track_caller]
fn assert_passes(src: &str) {
    let got = check(src);
    assert!(
        !got.has_errors(false),
        "{src}\n{:?}",
        got.resolve()
            .iter()
            .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
            .collect::<Vec<_>>()
    );
}

#[track_caller]
fn assert_rejects(src: &str, code: &str) {
    let got = errors(src);
    assert!(
        got.iter().any(|c| c == code),
        "{src}\nwant {code}, got {got:?}"
    );
}

#[track_caller]
fn assert_has_errors(src: &str) {
    let got = errors(src);
    assert!(!got.is_empty(), "{src}\nwant a type error");
}

/// The kinds of the parameters of each declaration.
type ParamKinds = BTreeMap<String, Vec<(String, Kind)>>;

/// The kinds of the local `data` and `type` declarations of `src`, and the kinds of their
/// parameters, as the type checker inferred them.
fn kinds_of(src: &str) -> (BTreeMap<String, Kind>, ParamKinds) {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0077.emet", src, &mut bag).expect("parses");
    let artifacts = check_module_with_artifacts("adr0077.emet", src, &module, &mut bag);
    assert!(!bag.has_errors(false), "{src}\n{:?}", codes(&bag));
    (artifacts.type_kinds, artifacts.type_param_kinds)
}

/// The hover form of the type of each top-level binding of `src`.
fn top_level_types_of(src: &str) -> BTreeMap<String, String> {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0077.emet", src, &mut bag).expect("parses");
    let artifacts = check_module_with_artifacts("adr0077.emet", src, &module, &mut bag);
    assert!(!bag.has_errors(false), "{src}\n{:?}", codes(&bag));
    artifacts
        .top_level_schemes
        .iter()
        .map(|(n, s)| (n.clone(), format_scheme_for_hover(s)))
        .collect()
}

/// The type of the signature of `name` in `src`.
fn signature_type(src: &str, name: &str) -> TypeExpr {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0077.emet", src, &mut bag).expect("parses");
    assert!(!bag.has_errors(false), "{src}\n{:?}", codes(&bag));
    module
        .decls
        .iter()
        .find_map(|d| match &d.node {
            Decl::TypeSig { name: n, ty, .. } if n == name => Some(ty.node.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("a signature of `{name}`"))
}

fn row() -> Kind {
    Kind::Row
}

fn star() -> Kind {
    Kind::Star
}

fn arrow(a: Kind, b: Kind) -> Kind {
    Kind::Arrow(Box::new(a), Box::new(b))
}

const TASK: &str = "\
effect Ask {
  ask :: Unit -> Int
}

effect Console2 {
  say :: Int -> Unit
}

data Task e a = Task (Unit -> <|e> a)

asker :: Unit -> <Ask> Int
asker u = perform ask ()
";

fn with_task(rest: &str) -> String {
    format!("{TASK}\n{rest}")
}

#[test]
fn adr0077_i1_infers_row_kind_from_tail_use() {
    let (kinds, params) = kinds_of(&with_task(""));
    assert_eq!(kinds["Task"], arrow(row(), arrow(star(), star())));
    assert_eq!(
        params["Task"],
        vec![("e".to_owned(), row()), ("a".to_owned(), star())]
    );
    let (_, params) = kinds_of("type Eff e a = Unit -> <|e> a\n");
    assert_eq!(params["Eff"][0], ("e".to_owned(), row()));
}

#[test]
fn adr0077_i2_rejects_non_row_arguments() {
    assert_rejects(
        &with_task("bad :: Task Int Int -> Int\nbad t = 0\n"),
        "E02110",
    );
}

#[test]
fn adr0077_i3_rejects_row_arguments_in_type_positions() {
    assert_rejects(&with_task("x :: Maybe (<Ask>)\nx = Nothing\n"), "E02110");
    assert_rejects(&with_task("x :: (<Ask>)\nx = 0\n"), "E02110");
}

#[test]
fn adr0077_i4_rejects_mixed_uses_of_parameters() {
    assert_rejects("data Bad e = Bad e (Unit -> <|e> Int)\n", "E02110");
    assert_passes("f :: e -> Unit -> <|e> Int\nf x u = 0\n");
}

#[test]
fn adr0077_i5_parses_row_arguments() {
    let mk = "\
mk :: Task (<Ask>) Int
mk = Task asker

t :: Task (<>) Int
t = Task (\\u -> 1)

g :: (<Ask> Int)
g = perform ask ()
";
    let src = with_task(mk);
    // `Task (<Ask>) Int` applies `Task` to the row `<Ask>` and to `Int`.
    let TypeExpr::App(head, int) = signature_type(&src, "mk") else {
        panic!("an application");
    };
    assert_eq!(int.node, TypeExpr::Con("Int".to_owned()));
    let TypeExpr::App(task, arg) = head.node else {
        panic!("an application");
    };
    assert_eq!(task.node, TypeExpr::Con("Task".to_owned()));
    let TypeExpr::RowArg(r) = arg.node else {
        panic!("a row argument: {:?}", arg.node);
    };
    assert_eq!(r.effects.len(), 1);
    assert!(r.tail.is_none());
    // `(<>)` is the empty row.
    let TypeExpr::App(head, _) = signature_type(&src, "t") else {
        panic!("an application");
    };
    let TypeExpr::App(_, arg) = head.node else {
        panic!("an application");
    };
    assert!(
        matches!(&arg.node, TypeExpr::RowArg(r) if r.effects.is_empty() && r.tail.is_none()),
        "{:?}",
        arg.node
    );
    // `(<Ask> Int)` is still an effect-annotated `Int`.
    assert!(
        matches!(signature_type(&src, "g"), TypeExpr::EffectAnnotated { .. }),
        "an effect-annotated type"
    );
    assert_passes(&src);
}

#[test]
fn adr0077_i8_row_arguments_are_invariant() {
    let src = with_task(
        "\
small :: Task (<Ask>) Int
small = Task asker

big :: Task (<Ask, Console2>) Int
big = small
",
    );
    assert_has_errors(&src);
    // The same rows in another order are the same type (I6).
    assert_passes(&with_task(
        "\
small :: Task (<Ask, Console2>) Int
small = Task (\\u -> 1)

big :: Task (<Console2, Ask>) Int
big = small
",
    ));
}

const RUN: &str = "\
run :: Task e Int -> <|e> Int
run t = case t of {
  Task f -> f ()
}

mk :: Task (<Ask>) Int
mk = Task asker
";

#[test]
fn adr0077_i9_shares_row_variables() {
    // The result of `run mk` has the effect `<Ask>` of the row argument of `mk`.
    let src = with_task(&format!("{RUN}\ngo :: Unit -> <Ask> Int\ngo u = run mk\n"));
    let types = top_level_types_of(&src);
    assert_eq!(types["go"], "Unit -> <Ask> Int", "{types:?}");
    assert_passes(&with_task(&format!(
        "{RUN}\ngo :: Unit -> <Ask> Int\ngo u = run mk\n"
    )));
    let inferred = with_task(&format!("{RUN}\ngo :: Unit -> Int\ngo u = run mk\n"));
    assert_eq!(top_level_types_of(&inferred)["go"], "Unit -> <Ask> Int");
    assert_rejects(
        &with_task(&format!("{RUN}\ngo :: Unit -> <> Int\ngo u = run mk\n")),
        "E04001",
    );
}

/// `k` applies the variable `f` of kind `Row -> *` to `e`, which the kind checker infers
/// to have kind `Row`, so `f e` and `<|e>` share the row variable `e`.
const VAR_HEAD: &str = "\
data Box e = Box (Unit -> <|e> Int)

k :: forall (f :: Row -> *) e. f e -> Unit -> <|e> Int
k x u = 0

mkBox :: Box (<Ask>)
mkBox = Box asker
";

#[test]
fn adr0077_i9_shares_row_variables_under_variable_heads() {
    let types = top_level_types_of(&with_task(VAR_HEAD));
    assert!(types["k"].contains("(<|e>)"), "{types:?}");
    assert_passes(&with_task(&format!(
        "{VAR_HEAD}\ngo :: Unit -> <Ask> Int\ngo u = k mkBox u\n"
    )));
    let inferred = with_task(&format!(
        "{VAR_HEAD}\ngo :: Unit -> Int\ngo u = k mkBox u\n"
    ));
    assert_eq!(top_level_types_of(&inferred)["go"], "Unit -> <Ask> Int");
    assert_rejects(
        &with_task(&format!(
            "{VAR_HEAD}\ngo :: Unit -> <> Int\ngo u = k mkBox u\n"
        )),
        "E04001",
    );
}

#[test]
fn adr0077_i10_row_kind_annotation() {
    let (kinds, _) = kinds_of("data D (e :: Row) = D\n");
    assert_eq!(kinds["D"], arrow(row(), star()));
    assert_rejects("data D (e :: Row) = D\n\nx :: D Int\nx = D\n", "E02110");
    // A `class` or an `effect` parameter cannot have kind `Row`.
    assert_rejects("class C (e :: Row)\n", "E02110");
    assert_rejects(
        "effect Lift (e :: Row) {\n  lift :: Unit -> Int\n}\n",
        "E02110",
    );
    // `forall` binders take the annotation too.
    assert_passes(&with_task(
        "f :: (forall (e :: Row). Task e Int -> Int) -> Int\nf g = 0\n",
    ));
}

#[test]
fn adr0077_i11_rejects_row_instance_heads() {
    assert_rejects(
        &with_task(
            "\
instance Functor (Task e) where {
  fmap f t = t
}
",
        ),
        "E02123",
    );
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

/// The rows I5 and I9 of the table without a user-defined effect at run time (also run on
/// the mSSA VM, which rejects user-defined effect handlers).
const A2: &str = "\
pureT :: Task (<>) Int
pureT = Task (\\u -> 2)

addT :: Int -> Task e Int -> Task e Int
addT n t = case t of {
  Task f -> Task (\\u -> f u + n)
}

main :: Int
main = run (addT 40 pureT)
";

/// The rows I5 and I9 with the effect `Ask`, run by both the direct evaluator and the
/// mCore -> Wasm backend.
const A2_ASK: &str = "\
main :: Int
main = handle (run mk) with {
  return x -> x
  ask () -> resume 40
} + 2
";

/// The stdout of `wasmtime run --invoke main` on `wasm`.
fn run_wasm_main(wasm: &[u8]) -> String {
    let bin = wasmtime();
    let dir = std::env::temp_dir().join(format!("emet-adr0077-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("a2.wasm");
    fs::write(&path, wasm).expect("write wasm");
    let out = std::process::Command::new(&bin)
        .args(["run", "--invoke", "main"])
        .arg(&path)
        .output()
        .unwrap_or_else(|e| panic!("run {}: {e}", bin.display()));
    let _ = fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "{} failed ({:?}): {}",
        bin.display(),
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn adr0077_a2_row_parameterized_values_agree_across_backends() {
    let eval = |src: &str| {
        compile_and_eval("adr0077.emet", src, "main", vec![], &EvalConfig::default())
            .map(|r| r.value)
            .map_err(|bag| codes(&bag))
    };
    let pure_src = format!(
        "data Task e a = Task (Unit -> <|e> a)\n\n\
         run :: Task e Int -> <|e> Int\n\
         run t = case t of {{\n  Task f -> f ()\n}}\n\n{A2}"
    );
    let direct_pure = eval(&pure_src);
    assert_eq!(direct_pure, Ok(int(42)));
    let compiled = compile_and_run_compiled(
        "adr0077.emet",
        &pure_src,
        "main",
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|r| r.value)
    .map_err(|bag| codes(&bag));
    assert_eq!(compiled, direct_pure);

    let ask_src = with_task(&format!("{RUN}\n{A2_ASK}"));
    assert_eq!(eval(&ask_src), Ok(int(42)));

    for src in [&pure_src, &ask_src] {
        let mut bag = DiagnosticBag::new();
        let module = parse_module("adr0077.emet", src, &mut bag).expect("parses");
        let artifacts =
            compile_module_to_artifacts("adr0077.emet", src, &module, &BuildConfig::default())
                .unwrap_or_else(|bag| panic!("{:?}", codes(&bag)));
        assert!(!artifacts.wasm.is_empty(), "a Wasm module");
        assert_eq!(run_wasm_main(&artifacts.wasm), "42");
    }
}

#[test]
fn adr0077_a3_explains_e02123() {
    let registry = DiagnosticRegistry::builtin();
    let code = "E02123";
    assert!(
        registry
            .get(DiagnosticCode::parse_normalized(code).expect("code"))
            .is_some(),
        "{code} is registered"
    );
    let out = run_explain(registry, &[code.to_owned()]);
    assert_eq!(out.exit_code, 0, "{code}: {}", out.stderr);
    assert!(out.stdout.starts_with("E02123: "), "{}", out.stdout);
}

fn fixture_path() -> PathBuf {
    repo_root().join("tests/fixtures/adr0077/top_level_types.txt")
}

fn emet_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            emet_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "emet") {
            out.push(p);
        }
    }
}

/// Whether `src` uses a row parameter or a row argument, so that I13 does not cover it: a
/// row argument `(<`, or a `data` or `type` declaration whose line has a row tail `|`.
fn uses_rows(src: &str) -> bool {
    src.contains("(<")
        || src.lines().any(|l| {
            let l = l.trim_start();
            let l = l.strip_prefix("pub ").unwrap_or(l);
            (l.starts_with("data ") || l.starts_with("type ")) && l.contains("<|")
        })
}

/// `file\tname\ttype` for each top-level binding of each `.emet` of `tests/` and `stdlib/`
/// that type checks and has no row parameter or row argument.
fn top_level_types() -> String {
    let root = repo_root();
    let mut files = Vec::new();
    emet_files(&root.join("tests"), &mut files);
    emet_files(&root.join("stdlib"), &mut files);
    let mut out = String::new();
    for path in files {
        let rel = path
            .strip_prefix(&root)
            .expect("under the repository")
            .to_string_lossy()
            .replace('\\', "/");
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        if uses_rows(&src) {
            continue;
        }
        let mut bag = DiagnosticBag::new();
        let Some(module) = parse_module(&rel, &src, &mut bag) else {
            continue;
        };
        let artifacts =
            check_module_with_boundary(&rel, &src, &module, &boundary_of(&rel, &src), &mut bag);
        // `E02126` (Emet ADR 0135) rejects a non-productive cycle and leaves
        // the types as they were.
        if bag.resolve().iter().any(|d| {
            d.severity() == emet::diagnostic::Severity::Error && d.code().as_str() != "E02126"
        }) {
            continue;
        }
        for (name, scheme) in &artifacts.top_level_schemes {
            out.push_str(&format!(
                "{rel}\t{name}\t{}\n",
                format_scheme_for_hover(scheme)
            ));
        }
    }
    out
}

/// The fixture was written by the type checker before this ADR, with
/// `EMET_ADR0077_BLESS=1 cargo test --test adr0077 adr0077_i13`. Each binding of the
/// fixture still type checks and keeps its type.
#[test]
fn adr0077_i13_programs_without_row_parameters_are_unchanged() {
    let got = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(top_level_types)
        .expect("spawn")
        .join()
        .expect("type check");
    if std::env::var_os("EMET_ADR0077_BLESS").is_some() {
        fs::create_dir_all(fixture_path().parent().expect("parent")).expect("mkdir");
        fs::write(fixture_path(), &got).expect("write fixture");
    }
    let want = fs::read_to_string(fixture_path()).expect("fixture");
    assert!(!want.is_empty(), "the fixture has types");
    let key = |line: &str| {
        let mut parts = line.splitn(3, '\t');
        let file = parts.next().unwrap_or_default().to_owned();
        let name = parts.next().unwrap_or_default().to_owned();
        let ty = parts.next().unwrap_or_default().to_owned();
        ((file, name), ty)
    };
    let got: BTreeMap<(String, String), String> = got.lines().map(key).collect();
    let diff: Vec<String> = want
        .lines()
        .map(key)
        .filter(|(k, ty)| got.get(k) != Some(ty))
        .map(|((file, name), ty)| {
            format!(
                "{file} {name}: want `{ty}`, got {:?}",
                got.get(&(file.clone(), name.clone()))
            )
        })
        .take(20)
        .collect();
    assert!(diff.is_empty(), "{}", diff.join("\n"));
}
