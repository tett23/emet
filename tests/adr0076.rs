//! Emet ADR 0076: System Fω types (rank-N `forall` and type operators).
//!
//! I2 is a unit test of `src/typesys.rs`, since it reads the solutions of inference
//! variables. A4 (the specification and the READMEs) is checked by hand, and A5 (the LSP
//! budget) by `bin/budget-check`.

#[path = "support/stdlib_boundary.rs"]
mod stdlib_boundary;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use emet::check::check_project_dir;
use emet::compiler::{BuildConfig, compile_and_run_compiled, compile_module_to_artifacts};
use emet::diagnostic::{DiagnosticBag, DiagnosticCode, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::fmt::format_source;
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use emet::typesys::{
    check_module_with_artifacts, check_module_with_boundary, format_scheme_for_hover,
};
use stdlib_boundary::boundary_of;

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
        .filter(|d| d.severity() == Severity::Error)
        .map(|d| d.code().as_str().to_owned())
        .collect()
}

/// The diagnostics of parsing and type checking `src`.
fn check(src: &str) -> DiagnosticBag {
    let mut bag = DiagnosticBag::new();
    if let Some(module) = parse_module("adr0076.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0076.emet", src, &module, &mut bag);
    }
    bag
}

/// The error codes of `src`.
fn errors(src: &str) -> Vec<String> {
    error_codes(&check(src))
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

/// The hover form of the type of each top-level binding of `src`.
fn top_level_types_of(src: &str) -> BTreeMap<String, String> {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0076.emet", src, &mut bag).expect("parses");
    let artifacts = check_module_with_artifacts("adr0076.emet", src, &module, &mut bag);
    assert!(!bag.has_errors(false), "{src}\n{:?}", codes(&bag));
    artifacts
        .top_level_schemes
        .iter()
        .map(|(n, s)| (n.clone(), format_scheme_for_hover(s)))
        .collect()
}

fn eval(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_eval("adr0076.emet", src, entry, vec![], &EvalConfig::default())
        .map(|r| r.value)
        .map_err(|bag| codes(&bag))
}

fn compiled(src: &str, entry: &str) -> Result<Value, Vec<String>> {
    compile_and_run_compiled(
        "adr0076.emet",
        src,
        entry,
        vec![],
        &EvalConfig::default(),
        &BuildConfig::default(),
    )
    .map(|r| r.value)
    .map_err(|bag| codes(&bag))
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

const PAIR: &str = "\
pair :: (forall a. a -> a) -> (Int, Bool)
pair f = (f 1, f True)
";

fn with_pair(rest: &str) -> String {
    format!("{PAIR}\n{rest}")
}

const I1_ID: &str = "
main :: (Int, Bool)
main = pair id
";

const I1_INC: &str = "
inc :: Int -> Int
inc x = x + 1

main :: (Int, Bool)
main = pair inc
";

const I1_WHERE: &str = "
main :: (Int, Bool)
main = pair myId
  where {
    myId x = x
  }
";

const I1_ROW: &str = "\
effPoly :: (forall e. (Int -> <|e> Int) -> <|e> Int) -> Int
effPoly g = 0

fixed :: (Int -> <Console> Int) -> <Console> Int
fixed h = h 1

main :: Int
main = effPoly fixed
";

#[test]
fn adr0076_i1_requires_polymorphic_argument() {
    assert_passes(&with_pair(I1_ID));
    assert_rejects(&with_pair(I1_INC), "E02116");
    assert_passes(&with_pair(I1_WHERE));
    assert_rejects(I1_ROW, "E02116");
}

const I3: &str = "\
f :: Int -> (forall a. a -> a)
f n = \\x -> x

g :: (forall a. Int -> a -> a) -> Int
g h = 0

main :: Int
main = g f
";

#[test]
fn adr0076_i3_no_deep_subsumption() {
    assert_rejects(I3, "E02116");
}

const I4_REF: &str = "\
data Ref s = Ref Int

run :: (forall s. Ref s -> a) -> a
run k = k (Ref 0)

leak :: Ref s -> Ref s
leak r = r

main :: Ref Int
main = run leak
";

const I4_ROW: &str = "\
useEff :: (forall e. (Int -> <|e> Int) -> r) -> r
useEff k = k (\\x -> x)

retFn :: (Int -> <|e> Int) -> (Int -> <|e> Int)
retFn g = g

main :: Int -> Int
main = useEff retFn
";

#[test]
fn adr0076_i4_rejects_skolem_escape() {
    assert_rejects(I4_REF, "E02116");
    assert_rejects(I4_ROW, "E02116");
}

const SYN_PAIR: &str = "\
type Pair a = (a, a)
";

#[test]
fn adr0076_i5_synonym_beta_eta_equality() {
    assert_passes(&format!(
        "{SYN_PAIR}\nsame :: Pair Int -> (Int, Int)\nsame x = x\n"
    ));
    assert_rejects(
        &format!("{SYN_PAIR}\ndiff :: Pair Int -> (Int, Bool)\ndiff x = x\n"),
        "E02101",
    );
    // An unapplied synonym reduces when a higher-kinded parameter is applied.
    assert_passes(&format!(
        "{SYN_PAIR}\ndata Box f = Box (f Int)\n\nunbox :: Box Pair -> (Int, Int)\nunbox (Box p) = p\n"
    ));
    assert_rejects(
        &format!(
            "{SYN_PAIR}\ndata Box f = Box (f Int)\n\nunbox :: Box Pair -> (Int, Bool)\nunbox (Box p) = p\n"
        ),
        "E02101",
    );
}

/// The error codes of `src`, or `None` when type checking does not stop within a minute.
fn errors_within_a_minute(src: &'static str) -> Option<Vec<String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let _ = tx.send(errors(src));
        })
        .expect("spawn");
    rx.recv_timeout(Duration::from_secs(60)).ok()
}

#[test]
fn adr0076_i6_rejects_recursive_synonyms() {
    for src in [
        "type T a = T a\n\nx :: T Int\nx = 1\n",
        "type A = B\n\ntype B = A\n\nx :: A\nx = 1\n",
    ] {
        let got = errors_within_a_minute(src).expect("type checking stops");
        assert!(got.iter().any(|c| c == "E02120"), "{src}\n{got:?}");
    }
}

const I7_DUP: &str = "\
mk :: (forall a. a -> f a) -> f Int
mk g = g 1

dup :: b -> (b, b)
dup x = (x, x)

main :: (Int, Int)
main = mk dup
";

const I7_JUST: &str = "\
mk2 :: Functor f => (forall a. a -> f a) -> f Int
mk2 g = g 1

main :: Maybe Int
main = fmap (\\x -> x + 1) (mk2 Just)
";

#[test]
fn adr0076_i7_solves_miller_patterns() {
    // `f := \\a. (a, a)`: the result is `(Int, Int)`.
    assert_passes(I7_DUP);
    assert_eq!(eval(I7_DUP, "main"), Ok(Value::Tuple(vec![int(1), int(1)])));
    assert_rejects(
        &I7_DUP.replace("main :: (Int, Int)", "main :: (Int, Bool)"),
        "E02101",
    );
    // `f := Maybe`, and `Functor Maybe` is found.
    assert_passes(I7_JUST);
    assert_eq!(
        eval(I7_JUST, "main"),
        eval("main :: Maybe Int\nmain = Just 2\n", "main")
    );
}

const I8: &str = "\
inc :: Int -> Int
inc x = x + 1

r :: Either String Int
r = fmap inc (Right 1)
";

#[test]
fn adr0076_i8_keeps_first_order_solutions() {
    assert_passes(I8);
    let tys = top_level_types_of(I8);
    assert_eq!(
        tys.get("r").map(String::as_str),
        Some("((Either String) Int)")
    );
}

#[test]
fn adr0076_i9_rejects_synonym_instance_heads() {
    assert_rejects(
        &format!("{SYN_PAIR}\ninstance Functor Pair where {{\n  fmap f (x, y) = (f x, f y)\n}}\n"),
        "E02118",
    );
}

#[test]
fn adr0076_i10_rejects_inner_constraints() {
    assert_rejects(
        "useShow :: (forall a. Show a => a -> String) -> Int\nuseShow f = 0\n",
        "E02119",
    );
}

#[test]
fn adr0076_i11_rejects_impredicative_types() {
    assert_rejects("xs :: List (forall a. a -> a)\nxs = []\n", "E02121");
    assert_rejects(
        "p :: (Int, forall a. a -> a)\np = (1, \\x -> x)\n",
        "E02121",
    );
}

const I12_AB: &str = "\
data A f = A (B f)

data B g = B (g Int)

x :: A Maybe
x = A (B (Just 1))
";

const I12_BA: &str = "\
data B g = B (g Int)

data A f = A (B f)

x :: A Maybe
x = A (B (Just 1))
";

#[test]
fn adr0076_i12_kind_inference_ignores_declaration_order() {
    assert_passes(I12_AB);
    assert_passes(I12_BA);
}

#[test]
fn adr0076_i13_infers_synonym_parameter_kinds() {
    let app = "type App f a = f a\n";
    assert_passes(&format!("{app}\nx :: App Maybe Int\nx = Just 1\n"));
    assert_rejects(&format!("{app}\ny :: App Int Int\ny = 1\n"), "E02110");
    // The kind can also be written.
    assert_passes("type App (f :: * -> *) a = f a\n\nx :: App Maybe Int\nx = Just 1\n");
}

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "emet_adr0076_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(&root).expect("create workspace");
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, content).expect("write file");
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn adr0076_i14_qualified_constructor_kinds() {
    let ws = TempWorkspace::new("qualified");
    ws.write(
        "emet.toml",
        "[package]\nname = \"qual_kinds\"\nversion = \"0.1.0\"\n",
    );
    ws.write("src/box.emet", "pub data Box a = Box a\n");
    ws.write(
        "src/main.emet",
        "\
import package::box

data Hold f = Hold (f Int)

useBox :: Functor box::Box => Int
useBox = 0

holds :: Hold box::Box -> Int
holds _ = 0

main :: Int
main = 0
",
    );
    let bag = check_project_dir(&ws.root);
    assert!(
        !bag.has_errors(false),
        "{:?}",
        bag.resolve()
            .iter()
            .map(|d| format!("{}: {}", d.code().as_str(), d.message()))
            .collect::<Vec<_>>()
    );
}

fn fixture_path() -> PathBuf {
    repo_root().join("tests/fixtures/adr0076/top_level_types.txt")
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
/// `EMET_ADR0076_BLESS=1 cargo test --test adr0076 adr0076_i15`. Each binding of the
/// fixture still type checks and keeps its type.
#[test]
fn adr0076_i15_programs_without_forall_are_unchanged() {
    let got = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(top_level_types)
        .expect("spawn")
        .join()
        .expect("type check");
    if std::env::var_os("EMET_ADR0076_BLESS").is_some() {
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

#[test]
fn adr0076_i16_rejects_mixed_binder_sorts() {
    assert_rejects("bad :: forall e. e -> <|e> Int\nbad x = 0\n", "E02110");
}

#[test]
fn adr0076_i17_rejects_empty_forall() {
    let mut bag = DiagnosticBag::new();
    let parsed = parse_module("adr0076.emet", "bad :: forall . Int\nbad = 1\n", &mut bag);
    assert!(parsed.is_none(), "`forall .` is a syntax error");
    assert!(
        codes(&bag).iter().any(|c| c.starts_with("E01")),
        "{:?}",
        codes(&bag)
    );
    // A `forall` with binders parses, and the formatter keeps it.
    let src = "pair :: (forall a (b :: *). a -> b -> a) -> Int\npair f = 0\n";
    let mut bag = DiagnosticBag::new();
    assert!(
        parse_module("adr0076.emet", src, &mut bag).is_some(),
        "{:?}",
        codes(&bag)
    );
    assert_eq!(
        format_source("adr0076.emet", src).map_err(|b| codes(&b)),
        Ok(src.to_owned())
    );
}

const I18: &str = "\
k :: (forall a. a -> f a a) -> Int
k g = 0

pair2 :: b -> c -> (b, c)
pair2 x y = (x, y)

main :: Int
main = k pair2
";

#[test]
fn adr0076_i18_reports_unsolved_applications() {
    assert_rejects(I18, "E02117");
}

const I19: &str = "\
data Ex where {
  MkEx :: a -> Ex
}

app2 :: a -> (a -> f a) -> f a
app2 v g = g v

dupl :: b -> (b, b)
dupl y = (y, y)

seqId :: Unit -> a -> a
seqId _ x = x

use :: Ex -> Int
use e = case e of {
  MkEx v -> seqId (const () (app2 v dupl)) 0
}
";

#[test]
fn adr0076_i19_gadt_skolems_keep_first_order() {
    // `?f x ~ (x, x)` with the existential `x` is solved first order, `?f := __Tuple2 x`,
    // as before this ADR.
    assert_passes(I19);
}

const I20_PAIR: &str = "
seqId :: Unit -> a -> a
seqId _ x = x

noisy :: Unit -> <Console> (a -> a)
noisy u = seqId (perform Console.print \"x\")

main :: (Int, Bool)
main = pair (noisy ())
";

const I20_PARTIAL: &str = "\
useE :: (forall e. (Int -> <|e> Int)) -> Int
useE g = 0

add :: Int -> Int -> Int
add x y = x + y

main :: Int
main = useE (add 1)
";

const I20_WHERE: &str = "\
effect State s {
  get :: Unit -> s
  put :: s -> Unit
}

seqId :: Int -> a -> a
seqId _ x = x

main :: Int
main = w 1
  where {
    w :: forall a. a -> a
    w = seqId (perform get ())
  }
";

#[test]
fn adr0076_i20_rejects_effectful_generalization() {
    assert_rejects(&with_pair(I20_PAIR), "E02122");
    assert_passes(I20_PARTIAL);
    assert_rejects(I20_WHERE, "E02122");
}

const I21_WHERE: &str = "\
main :: Int
main = 0
  where {
    w = \\g -> (g 1, g True)
  }
";

#[test]
fn adr0076_i21_checks_lambdas_against_polytypes() {
    assert_passes(&with_pair("main :: (Int, Bool)\nmain = pair (\\x -> x)\n"));
    assert_eq!(
        eval(
            &with_pair("main :: (Int, Bool)\nmain = pair (\\x -> x)\n"),
            "main"
        ),
        Ok(Value::Tuple(vec![int(1), Value::Bool(true)]))
    );
    assert_rejects(
        &with_pair("main :: (Int, Bool)\nmain = pair (\\x -> x + 1)\n"),
        "E02116",
    );
    assert_passes(
        "use :: ((forall a. a -> a) -> (Int, Bool)) -> Int\nuse k = 0\n\nmain :: Int\nmain = use (\\g -> (g 1, g True))\n",
    );
    assert_rejects(I21_WHERE, "E02101");
}

/// A rank-2 argument and a constructor field of a `forall` type. The direct evaluator and
/// the mSSA VM, which executes the program that the Wasm backend compiles, return the same
/// value; the program also builds to Wasm.
const A2: &str = "\
data Poly = Poly (forall a. a -> a)

applyPoly :: Poly -> (Int, Bool)
applyPoly (Poly f) = (f 1, f True)

pair :: (forall a. a -> a) -> (Int, Bool)
pair f = (f 2, f False)

myId :: a -> a
myId x = x

first :: (Int, Bool) -> Int
first (n, _) = n

main :: Int
main = first (applyPoly (Poly myId)) + first (pair (\\x -> x)) * 10
";

#[test]
fn adr0076_a2_rank2_programs_agree_across_backends() {
    let direct = eval(A2, "main");
    assert_eq!(direct, Ok(int(21)));
    assert_eq!(compiled(A2, "main"), direct);
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0076.emet", A2, &mut bag).expect("parses");
    let artifacts =
        compile_module_to_artifacts("adr0076.emet", A2, &module, &BuildConfig::default())
            .unwrap_or_else(|bag| panic!("{:?}", codes(&bag)));
    assert!(!artifacts.wasm.is_empty(), "a Wasm module");
}

#[test]
fn adr0076_a3_explains_new_codes() {
    let registry = DiagnosticRegistry::builtin();
    for n in 16..=22 {
        let code = format!("E021{n}");
        assert!(
            registry
                .get(DiagnosticCode::parse_normalized(&code).expect("code"))
                .is_some(),
            "{code} is registered"
        );
        let out = run_explain(registry, std::slice::from_ref(&code));
        assert_eq!(out.exit_code, 0, "{code}: {}", out.stderr);
        assert!(
            out.stdout.starts_with(&format!("{code}: ")),
            "{}",
            out.stdout
        );
    }
}
