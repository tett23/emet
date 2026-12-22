//! Emet ADR 0078: prenex kind polymorphism.
//!
//! I4 is also a unit test of `src/typesys.rs`, since it reads how an inference variable is
//! solved. A3 (the specification and the READMEs) is checked by hand, and A4 (the LSP
//! budget) by `bin/budget-check`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use emet::compiler::{BuildConfig, compile_and_run_compiled, compile_module_to_artifacts};
use emet::diagnostic::{DiagnosticBag, Severity};
use emet::eval::{EvalConfig, Value, compile_and_eval};
use emet::numeric::BigInt;
use emet::syntax::parse_module;
use emet::typesys::{check_module_with_artifacts, format_scheme_for_hover};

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
    if let Some(module) = parse_module("adr0078.emet", src, &mut bag) {
        let _ = check_module_with_artifacts("adr0078.emet", src, &module, &mut bag);
    }
    bag
}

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

/// The kind schemes of the local `data` and `type` declarations of `src`, as the type
/// checker inferred them.
fn kind_schemes_of(src: &str) -> BTreeMap<String, String> {
    let mut bag = DiagnosticBag::new();
    let module = parse_module("adr0078.emet", src, &mut bag).expect("parses");
    let artifacts = check_module_with_artifacts("adr0078.emet", src, &module, &mut bag);
    assert!(!bag.has_errors(false), "{src}\n{:?}", codes(&bag));
    artifacts
        .type_kind_schemes
        .iter()
        .map(|(n, k)| (n.clone(), k.to_string()))
        .collect()
}

const PROXY: &str = "data Proxy t = Proxy\n";

fn with_proxy(rest: &str) -> String {
    format!("{PROXY}\n{rest}")
}

#[test]
fn adr0078_i1_generalizes_unsolved_kinds() {
    let kinds = kind_schemes_of(PROXY);
    assert_eq!(kinds["Proxy"], "forall k. k -> *");
    let kinds = kind_schemes_of("data Unit2 = Unit2\n");
    assert_eq!(kinds["Unit2"], "*");
}

#[test]
fn adr0078_i2_instantiates_kind_schemes_per_use() {
    assert_passes(&with_proxy(
        "f :: Proxy Int -> Proxy Maybe -> Int\nf a b = 0\n",
    ));
}

const APP: &str = "data App (f :: k -> *) (a :: k) = App (f a)\n";

#[test]
fn adr0078_i3_kind_variable_annotations() {
    let annotated = "data Proxy (t :: k) = Proxy\n";
    assert_eq!(kind_schemes_of(annotated)["Proxy"], "forall k. k -> *");
    assert_passes(&format!(
        "{annotated}\nx :: Proxy (Either Int)\nx = Proxy\n"
    ));
    assert_eq!(kind_schemes_of(APP)["App"], "forall k. (k -> *) -> k -> *");
    assert_passes(&format!(
        "{PROXY}\n{APP}\nx :: App Proxy Maybe -> Int\nx a = 0\n"
    ));
    assert_rejects(
        &format!("{APP}\nx :: App Maybe Maybe -> Int\nx a = 0\n"),
        "E02110",
    );
    assert_rejects("data T (a :: k) where {\n  TI :: T Int\n}\n", "E02110");
    // Kind variables in `forall` binder annotations are quantified at the signature head
    // (section 7).
    assert_passes(&with_proxy(
        "f :: (forall (a :: k). Proxy a -> Int) -> Int\nf g = 0\n\nh :: Proxy a -> Int\nh p = 1\n\nhStar :: forall (a :: *). Proxy a -> Int\nhStar p = 2\n\ncallF :: Int\ncallF = f (\\p -> h p) + f (\\p -> hStar p)\n",
    ));
    assert_rejects(
        &with_proxy(
            "pm :: Proxy Maybe\npm = Proxy\n\nf :: (forall (a :: k). Proxy a -> Int) -> Int\nf g = g pm\n",
        ),
        "E02110",
    );
}

#[test]
fn adr0078_i4_checks_meta_kinds() {
    assert_rejects(
        &with_proxy(
            "q :: Proxy a -> a -> Int\nq p x = 0\n\np :: Proxy Maybe\np = Proxy\n\nr = q p\n",
        ),
        "E02110",
    );
}

#[test]
fn adr0078_i5_instances_at_different_kinds() {
    assert_passes("class C t where {}\n\ninstance C Int where {}\n\ninstance C Maybe where {}\n");
}

#[test]
fn adr0078_i6_monomorphic_within_components() {
    assert_passes("data R f = R (f Int) (R Maybe)\n");
    assert_rejects("data S a = S (S Int) (S Maybe)\n", "E02110");
}

#[test]
fn adr0078_i7_gadt_kinds_stay_monomorphic() {
    assert_rejects(
        "data T a where {\n  TI :: T Int\n  TM :: T Maybe\n}\n",
        "E02110",
    );
}

#[test]
fn adr0078_i8_effect_parameters_default_to_star() {
    let effect = "effect E a {\n  op :: Unit -> Unit\n}\n";
    assert_passes(&format!("{effect}\nf :: Unit -> <E Int> Unit\nf u = u\n"));
    assert_rejects(
        &format!("{effect}\nf :: Unit -> <E Maybe> Unit\nf u = u\n"),
        "E02110",
    );
}

#[test]
fn adr0078_i10_generalizes_local_kinds() {
    assert_passes(&with_proxy(
        "both :: Int -> (Proxy Int, Proxy Maybe)\nboth n = (h n, h n)\n  where {\n    h x = Proxy\n  }\n",
    ));
}

fn int(n: i64) -> Value {
    Value::Int(BigInt::from_i64(n))
}

/// The rows I2 and I5 of the table: a kind-polymorphic type used at two kinds in one
/// signature, and a kind-polymorphic class with instances at two kinds.
const A2: &str = "\
data Proxy t = Proxy

class Describe t where {
  describe :: Proxy t -> Int
}

instance Describe Int where {
  describe p = 1
}

instance Describe Maybe where {
  describe p = 40
}

f :: Proxy Int -> Proxy Maybe -> Int
f a b = describe a + describe b + 1

main :: Int
main = f Proxy Proxy
";

/// Runs `wasm` via `EMET_WASMTIME` or `wasmtime` on `PATH` when available, returning
/// the stdout of `wasmtime run --invoke main`.
fn run_wasm_main(wasm: &[u8]) -> Option<String> {
    let bin = std::env::var_os("EMET_WASMTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("wasmtime"));
    let dir = std::env::temp_dir().join(format!("emet-adr0078-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("a2.wasm");
    fs::write(&path, wasm).expect("write wasm");
    let out = std::process::Command::new(&bin)
        .args(["run", "--invoke", "main"])
        .arg(&path)
        .output();
    let _ = fs::remove_dir_all(&dir);
    let out = match out {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => panic!("run {}: {e}", bin.display()),
    };
    assert!(
        out.status.success(),
        "{} failed ({:?}): {}",
        bin.display(),
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Constrained polymorphic caller of a kind-polymorphic class at both kinds.
const A2_CONSTRAINED: &str = "\
data Proxy t = Proxy

class Describe t where {
  describe :: Proxy t -> Int
}

instance Describe Int where {
  describe p = 1
}

instance Describe Maybe where {
  describe p = 40
}

useDescribe :: Describe t => Proxy t -> Int
useDescribe p = describe p

pInt :: Proxy Int
pInt = Proxy

pMaybe :: Proxy Maybe
pMaybe = Proxy

main :: Int
main = useDescribe pInt + useDescribe pMaybe + 1
";

/// The direct evaluator and the mSSA VM, which executes the program that the Wasm backend
/// compiles, return the same value, and the program builds to Wasm. The Wasm module is
/// also run by `wasmtime` when `EMET_WASMTIME` or `wasmtime` on `PATH` is present.
#[test]
fn adr0078_a2_kind_polymorphic_programs_agree_across_backends() {
    for src in [A2, A2_CONSTRAINED] {
        let direct = compile_and_eval("adr0078.emet", src, "main", vec![], &EvalConfig::default())
            .map(|r| r.value)
            .map_err(|bag| codes(&bag));
        assert_eq!(direct, Ok(int(42)));
        let compiled = compile_and_run_compiled(
            "adr0078.emet",
            src,
            "main",
            vec![],
            &EvalConfig::default(),
            &BuildConfig::default(),
        )
        .map(|r| r.value)
        .map_err(|bag| codes(&bag));
        assert_eq!(compiled, direct);
        let mut bag = DiagnosticBag::new();
        let module = parse_module("adr0078.emet", src, &mut bag).expect("parses");
        let artifacts =
            compile_module_to_artifacts("adr0078.emet", src, &module, &BuildConfig::default())
                .unwrap_or_else(|bag| panic!("{:?}", codes(&bag)));
        assert!(!artifacts.wasm.is_empty(), "a Wasm module");
        if let Some(stdout) = run_wasm_main(&artifacts.wasm) {
            assert_eq!(stdout, "42");
        }
    }
}

fn fixture_path() -> PathBuf {
    repo_root().join("tests/fixtures/adr0078/top_level_types.txt")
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
        let artifacts = check_module_with_artifacts(&rel, &src, &module, &mut bag);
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

/// The fixture was written by the type checker before this ADR (after ADR 0076 and ADR
/// 0077), with `EMET_ADR0078_BLESS=1 cargo test --test adr0078 adr0078_i9`. Each binding of
/// the fixture still type checks and keeps its type.
#[test]
fn adr0078_i9_accepted_programs_are_unchanged() {
    let got = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(top_level_types)
        .expect("spawn")
        .join()
        .expect("type check");
    if std::env::var_os("EMET_ADR0078_BLESS").is_some() {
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
