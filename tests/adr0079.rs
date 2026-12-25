//! Emet ADR 0079: lambda expressions `\p1 … pn -> e`.
//!
//! A3 (the specification and the READMEs describe lambdas) is checked by hand, and A4
//! (the LSP budget) by `bin/budget-check`.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use emet::compiler::{BuildConfig, compile_and_run_compiled, compile_module_to_artifacts};
use emet::diagnostic::{Diagnostic, DiagnosticBag};
use emet::eval::{
    EvalConfig, HostEffectHandler, Value, compile_and_eval, compile_and_eval_with_host,
};
use emet::fmt::format_source;
use emet::numeric::BigInt;
use emet::syntax::{BinOp, Decl, EqBody, Expr, Module, Pattern, parse_module};
use emet::typesys::{
    CompileBoundary, check_module_with_artifacts, check_module_with_boundary,
    format_scheme_for_hover, format_ty_for_hover,
};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .iter()
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

fn error_codes(bag: &DiagnosticBag) -> Vec<String> {
    bag.resolve()
        .iter()
        .filter(|d| d.severity() == emet::diagnostic::Severity::Error)
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

fn eval(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_eval("adr0079.emet", src, entry, vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| codes(&bag))
}

fn compiled(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_run_compiled(
        "adr0079.emet",
        src,
        entry,
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|r| r.value)
    .map_err(|bag| codes(&bag))
}

fn parse(src: &str) -> Result<Module, Vec<String>> {
    let mut bag = DiagnosticBag::new();
    parse_module("adr0079.emet", src, &mut bag).ok_or_else(|| codes(&bag))
}

/// The diagnostics of parsing and type checking `src`.
fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0079.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0079.emet", src, &module, &mut bag);
    }
    bag
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

fn ints(ns: &[i64]) -> Value {
    Value::List(ns.iter().map(|n| int(*n)).collect())
}

/// The body of the first equation named `name`.
fn body_of<'a>(module: &'a Module, name: &str) -> &'a Expr {
    module
        .decls
        .iter()
        .find_map(|d| match &d.node {
            Decl::FunEq(eq) if eq.name == name => match &eq.body {
                EqBody::Simple(e) => Some(&e.node),
                EqBody::Guarded(_) | EqBody::With { .. } => None,
            },
            _ => None,
        })
        .unwrap_or_else(|| panic!("no equation `{name}`"))
}

fn var_names(params: &[emet::syntax::Spanned<Pattern>]) -> Vec<String> {
    params
        .iter()
        .map(|p| match &p.node {
            Pattern::Var(v) => v.clone(),
            Pattern::Wildcard => "_".to_owned(),
            other => format!("{other:?}"),
        })
        .collect()
}

const CURRIED: &str = "\
f :: Int -> Int -> Int
f x = \\y -> x + y

main :: Int
main = f 1 2
";

const NO_PARAMS: &str = "\
g :: Int
g = \\ -> 1
";

const RIGHTMOST: &str = "\
h :: Int -> Int
h = \\x -> x + 1 * 2

main :: Int
main = h 1
";

const ARG_POSITION: &str = "\
m :: List Int -> List Int
m xs = map \\x -> x xs
";

const TERNARY_ELSE: &str = "\
sel :: Bool -> (Int -> Int) -> Int -> Int
sel c f = c ? f : \\x -> x

main :: Int
main = sel False (\\x -> x + 1) 5
";

const SHADOW: &str = "\
k :: Int -> Int
k x = (\\x -> x * 2) 3

main :: Int
main = k 10
";

const PURE_CREATION: &str = "\
k :: (Unit -> <Console> Unit) -> Int
k _ = 1

main :: Int
main = k (\\_ -> perform Console.print \"x\")
";

const CURRY: &str = "\
add :: Int -> Int -> Int
add = \\x y -> x + y

add2 :: Int -> Int -> Int
add2 = \\x -> \\y -> x + y

main :: (Int, Int, List Int)
main = (add 1 2, add2 1 2, map (add 1) [1, 2])
";

const WHERE_INFER: &str = "\
main :: Int
main = 0
  where {
    w = \\x _ -> perform Console.print x
  }
";

const CHECK_PARAM: &str = "\
inc :: List Int -> List Int
inc xs = map (\\y -> y + 1) xs

main :: List Int
main = inc [1, 2]
";

const CHECK_EFFECT: &str = "\
run :: (Int -> Unit) -> Int
run _ = 1

main :: Int
main = run (\\_ -> perform Console.print \"x\")
";

/// The program of [`CHECK_EFFECT`] with a pure `where` function in place of the lambda.
const CHECK_EFFECT_WHERE: &str = "\
run :: (Int -> Unit) -> Int
run _ = 1

main :: Int
main = run p
  where {
    p :: Int -> Unit
    p _ = perform Console.print \"x\"
  }
";

const NOT_EXHAUSTIVE: &str = "\
fromJust' :: Maybe Int -> Int
fromJust' = \\(Just x) -> x
";

const EXHAUSTIVE: &str = "\
sum2 :: (Int, Int) -> Int
sum2 = \\(a, b) -> a + b

main :: Int
main = sum2 (1, 2)
";

#[test]
fn adr0079_i1_parses_lambdas() {
    // `f x = \y -> x + y`
    let module = parse(CURRIED).expect("parses");
    let Expr::Lambda { params, body } = body_of(&module, "f") else {
        panic!("`f` is not a lambda: {:?}", body_of(&module, "f"));
    };
    assert_eq!(var_names(params), ["y"]);
    assert!(matches!(body.node, Expr::BinOp { op: BinOp::Add, .. }));
    assert_eq!(eval(CURRIED, "main"), Ok(int(3)));

    // `\ -> 1` has no parameter.
    let err = parse(NO_PARAMS).expect_err("a lambda without parameters is an error");
    assert!(err.iter().any(|c| c == "E01009"), "{err:?}");

    // The body extends as far right as possible.
    let module = parse(RIGHTMOST).expect("parses");
    let Expr::Lambda { params, body } = body_of(&module, "h") else {
        panic!("`h` is not a lambda");
    };
    assert_eq!(var_names(params), ["x"]);
    let Expr::BinOp {
        op: BinOp::Add,
        lhs,
        rhs,
    } = &body.node
    else {
        panic!("the body is not `x + 1 * 2`: {:?}", body.node);
    };
    assert_eq!(lhs.node, Expr::Var("x".to_owned()));
    assert!(matches!(rhs.node, Expr::BinOp { op: BinOp::Mul, .. }));
    assert_eq!(eval(RIGHTMOST, "main"), Ok(int(3)));

    // A lambda in an argument position needs parentheses.
    let err = parse(ARG_POSITION).expect_err("a bare lambda argument is an error");
    assert!(err.iter().any(|c| c == "E01009"), "{err:?}");

    // The false branch of a ternary is an `Expr`.
    let module = parse(TERNARY_ELSE).expect("parses");
    let Expr::Ternary { else_br, .. } = body_of(&module, "sel") else {
        panic!("`sel` is not a ternary");
    };
    assert!(
        matches!(else_br.node, Expr::Lambda { .. }),
        "{:?}",
        else_br.node
    );
    assert_eq!(eval(TERNARY_ELSE, "main"), Ok(int(5)));
}

#[test]
fn adr0079_i2_captures_outer_variables() {
    assert_eq!(eval(CURRIED, "main"), Ok(int(3)));
    assert_eq!(eval(SHADOW, "main"), Ok(int(6)));
}

struct Recorder(RefCell<Vec<String>>);

impl HostEffectHandler for Recorder {
    fn handle_host_effect(
        &self,
        effect: &str,
        op: &str,
        _args: &[Value],
    ) -> Result<Value, Diagnostic> {
        self.0.borrow_mut().push(format!("{effect}.{op}"));
        Ok(Value::Unit)
    }
}

#[test]
fn adr0079_i3_lambda_creation_is_pure() {
    let host = Recorder(RefCell::new(Vec::new()));
    let got = compile_and_eval_with_host(
        "adr0079.emet",
        PURE_CREATION,
        "main",
        vec![],
        &EvalConfig::default(),
        &host,
    )
    .map(|r| r.value)
    .map_err(|bag| codes(&bag));
    assert_eq!(got, Ok(int(1)));
    assert!(host.0.borrow().is_empty(), "{:?}", host.0.borrow());
}

#[test]
fn adr0079_i4_multi_parameter_lambdas_curry() {
    assert_eq!(
        eval(CURRY, "main"),
        Ok(Value::Tuple(vec![int(3), int(3), ints(&[2, 3])]))
    );
}

/// The types that the type checker recorded for the local name `name`.
fn local_types(src: &str, name: &str) -> Vec<String> {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0079.emet", src, &mut bag).expect("parses");
    let artifacts = check_module_with_artifacts("adr0079.emet", src, &module, &mut bag);
    assert!(!bag.has_errors(false), "{:?}", codes(&bag));
    artifacts
        .local_types
        .values()
        .filter(|(n, _)| n == name)
        .map(|(_, ty)| format_ty_for_hover(ty))
        .collect()
}

#[test]
fn adr0079_i5_infers_inner_arrows_pure() {
    let tys = local_types(WHERE_INFER, "w");
    let [ty] = tys.as_slice() else {
        panic!("one type for `w`: {tys:?}");
    };
    let flat: String = ty.chars().filter(|c| !matches!(c, '(' | ')')).collect();
    let parts: Vec<&str> = flat.split(" -> ").collect();
    let [first, second, last] = parts.as_slice() else {
        panic!("`w` has two arrows: {ty}");
    };
    assert_eq!(*first, "String", "{ty}");
    assert!(
        second
            .chars()
            .next()
            .is_some_and(|c| c.is_lowercase() || c == '?')
            && !second.contains('<'),
        "the second parameter is a type variable and its arrow is pure: {ty}"
    );
    assert_eq!(*last, "<Console> Unit", "{ty}");
}

#[test]
fn adr0079_i6_checks_parameters_against_expected() {
    assert_eq!(local_types(CHECK_PARAM, "y"), ["Int"]);
    assert_eq!(eval(CHECK_PARAM, "main"), Ok(ints(&[2, 3])));

    let want = error_codes(&check(CHECK_EFFECT_WHERE));
    assert!(!want.is_empty(), "the `where` form is rejected");
    assert_eq!(error_codes(&check(CHECK_EFFECT)), want);
}

#[test]
fn adr0079_i7_checks_exhaustiveness() {
    let got = error_codes(&check(NOT_EXHAUSTIVE));
    assert!(got.iter().any(|c| c == "E02103"), "{got:?}");
    assert_eq!(error_codes(&check(EXHAUSTIVE)), Vec::<String>::new());
    assert_eq!(eval(EXHAUSTIVE, "main"), Ok(int(3)));
}

fn nested_lambdas(n: usize) -> String {
    format!("x = {}1\n", "\\a -> ".repeat(n))
}

#[test]
fn adr0079_i8_counts_lambda_nesting() {
    let mut bag = DiagnosticBag::new();
    let ok = parse_module("adr0079.emet", &nested_lambdas(256), &mut bag);
    assert!(ok.is_some(), "{:?}", codes(&bag));

    let mut bag = DiagnosticBag::new();
    let too_deep = parse_module("adr0079.emet", &nested_lambdas(257), &mut bag);
    assert!(too_deep.is_none());
    let found: Vec<(String, String)> = bag
        .resolve()
        .iter()
        .map(|d| (d.code().as_str().to_owned(), d.message().to_owned()))
        .collect();
    assert!(
        found
            .iter()
            .any(|(c, m)| c == "E01009" && m == "syntax nesting depth exceeds maximum of 256"),
        "{found:?}"
    );
}

/// `map` over a list of `Int`, defined in the program, since the mSSA VM does not have the
/// standard `map` (`List.map`).
const MAP_INT: &str = "
mapInt :: (Int -> Int) -> List Int -> List Int
mapInt _ [] = []
mapInt f (x : rest) = f x : mapInt f rest
";

/// The programs of the table that pass run in the direct evaluator and in the mSSA VM, which
/// executes the program that the Wasm backend compiles, and build to Wasm. In the mSSA VM,
/// `map` is the `mapInt` of [`MAP_INT`]. The mSSA VM does not run effect operations
/// (`src/compiler/mssa.rs`), so the program that only creates an effectful lambda is
/// compared by building it.
#[test]
fn adr0079_i9_lambdas_agree_across_backends() {
    for src in [
        CURRIED,
        RIGHTMOST,
        TERNARY_ELSE,
        SHADOW,
        PURE_CREATION,
        CURRY,
        CHECK_PARAM,
        EXHAUSTIVE,
    ] {
        let direct = eval(src, "main");
        assert!(direct.is_ok(), "{src}: {direct:?}");
        if src != PURE_CREATION {
            let vm_src = format!("{}{MAP_INT}", src.replace("map (", "mapInt ("));
            assert_eq!(compiled(&vm_src, "main"), direct, "{vm_src}");
        }
        let module = parse(src).expect("parses");
        let artifacts =
            compile_module_to_artifacts("adr0079.emet", src, &module, &BuildConfig::default())
                .unwrap_or_else(|bag| panic!("{src}: {:?}", codes(&bag)));
        assert!(!artifacts.wasm.is_empty(), "{src}: a Wasm module");
    }
}

fn fixture_path() -> PathBuf {
    repo_root().join("tests/fixtures/adr0079/top_level_types.txt")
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

/// `file\tname\ttype` for each top-level binding of each `.emet` of `tests/` and `stdlib/`
/// that type checks.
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
        let mut bag = DiagnosticBag::new();
        let Some(module) = parse_module(&rel, &src, &mut bag) else {
            continue;
        };
        // Only the standard library can import `std::builtin` (Emet ADR 0156).
        let boundary = match rel.strip_prefix("stdlib/") {
            Some(name) if src.contains("import std::builtin") => CompileBoundary::StdlibSelf {
                self_module: name.trim_end_matches(".emet").replace('/', "."),
            },
            _ => CompileBoundary::Standard,
        };
        let artifacts = check_module_with_boundary(&rel, &src, &module, &boundary, &mut bag);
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
/// `EMET_ADR0079_BLESS=1 cargo test --test adr0079 adr0079_i10`.
#[test]
fn adr0079_i10_programs_without_lambdas_are_unchanged() {
    let got = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(top_level_types)
        .expect("spawn")
        .join()
        .expect("type check");
    if std::env::var_os("EMET_ADR0079_BLESS").is_some() {
        fs::create_dir_all(fixture_path().parent().expect("parent")).expect("mkdir");
        fs::write(fixture_path(), &got).expect("write fixture");
    }
    let want = fs::read_to_string(fixture_path()).expect("fixture");
    assert!(!want.is_empty(), "the fixture has types");
    let diff: Vec<String> = want
        .lines()
        .zip(got.lines())
        .filter(|(w, g)| w != g)
        .map(|(w, g)| format!("- {w}\n+ {g}"))
        .take(20)
        .collect();
    assert!(
        diff.is_empty() && want.lines().count() == got.lines().count(),
        "{} vs {} lines\n{}",
        want.lines().count(),
        got.lines().count(),
        diff.join("\n")
    );
}

#[test]
fn adr0079_a2_format_is_idempotent() {
    for src in [
        CURRIED,
        RIGHTMOST,
        TERNARY_ELSE,
        SHADOW,
        PURE_CREATION,
        CURRY,
        WHERE_INFER,
        CHECK_PARAM,
        CHECK_EFFECT,
        NOT_EXHAUSTIVE,
        EXHAUSTIVE,
    ] {
        let once = format_source("adr0079.emet", src)
            .unwrap_or_else(|bag| panic!("{src}: {:?}", codes(&bag)));
        let twice = format_source("adr0079.emet", &once)
            .unwrap_or_else(|bag| panic!("{once}: {:?}", codes(&bag)));
        assert_eq!(once, twice, "{src}");
        assert!(once.contains("\\"), "{once}");
    }
    let once = format_source("adr0079.emet", "add = \\x  y   ->  x + y\n").expect("formats");
    assert_eq!(once, "add = \\x y -> x + y\n");
}
