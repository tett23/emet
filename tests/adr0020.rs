use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::diagnostic::{DiagnosticCode, Severity};
use emet::explain::{DiagnosticRegistry, run_explain};
use emet::json::{JsonValue, parse_json};
use emet::lint::{lint_project_dir, lint_source};
use emet::module::{ModuleId, PackageOrigin};
use emet::run_cli;
use emet::scope::{
    BinderKind, ExportedModuleSymbols, Namespace, ScopeTarget, resolve_module_scope,
};
use emet::syntax::parse_module;

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("emet-adr0020-{label}-{}-{id}", std::process::id()));
        if root.exists() {
            let _ = fs::remove_dir_all(&root);
        }
        fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, content).expect("write temp file");
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run_cli_captured(args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[test]
fn adr0020_i1_shadowing_unused_param_e07102_and_unqualified_import_e07101() {
    // 1. Lexical shadowing in `case`: outer `x` is shadowed by inner `x` -> outer `x` gets E07102,
    //    while inner `x` and `y` do not.
    let shadow_src = "\
f :: Int -> Int -> Int
f x y = case y of {
  x -> x
}

main :: Int
main = f 1 2
";
    let bag = lint_source("shadow.emet", shadow_src);
    let diags = bag.resolve();
    let unused_params: Vec<_> = diags
        .iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E07102"))
        .collect();
    assert_eq!(
        unused_params.len(),
        1,
        "expected exactly 1 E07102 for outer shadowed `x`, got: {unused_params:?}"
    );
    assert_eq!(unused_params[0].span().line, 2);
    assert!(unused_params[0].message().contains("`x`"));

    // 2. Shadowing in `where` helper and `handle` clauses; `_` prefix and wildcard remain exempt.
    let nested_src = "\
effect Ask {
  ask :: Unit -> Int
}

g :: Int -> Int
g x = helper 10
  where {
    helper :: Int -> Int
    helper x = x + 1
  }

h :: Int -> Int -> Int
h _ignored outer = handle (perform Ask.ask ()) with {
  return outer -> outer
  ask () -> resume 0
}

ok :: Int -> Int
ok _ = 42

main :: Int
main = g 1 + h 2 3 + ok 4
";
    let nested_bag = lint_source("nested.emet", nested_src);
    let nested_e07102: Vec<_> = nested_bag
        .resolve()
        .into_iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E07102"))
        .collect();
    assert_eq!(
        nested_e07102.len(),
        2,
        "expected E07102 on outer `x` in `g` and outer `outer` in `h`, got: {nested_e07102:?}"
    );
    assert!(
        nested_e07102
            .iter()
            .any(|d| d.span().line == 6 && d.message().contains("`x`"))
    );
    assert!(
        nested_e07102
            .iter()
            .any(|d| d.span().line == 13 && d.message().contains("`outer`"))
    );

    // 3. `std::Prelude` never triggers E07101; `std::List` used via type/unqualified/qualified fn
    //    never triggers E07101; unused `std::Map` triggers E07101 even if a local param is named `empty`.
    let std_imports_src = "\
import std::Prelude
import std::List
import std::Map

sumLen :: List Int -> Int
sumLen xs = List.length xs

shadowMap :: Int -> Int
shadowMap empty = empty + 1

main :: Int
main = sumLen [1, 2] + shadowMap 3
";
    let std_bag = lint_source("std_imports.emet", std_imports_src);
    let std_e07101: Vec<_> = std_bag
        .resolve()
        .into_iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E07101"))
        .collect();
    assert_eq!(
        std_e07101.len(),
        1,
        "expected E07101 only for unused `std::Map`, got: {std_e07101:?}"
    );
    assert!(std_e07101[0].message().contains("Map"));

    // 4. Multi-module project: unqualified import usage vs shadowed unused import.
    let ws = TempWorkspace::new("i1-pkg");
    ws.write(
        "emet.toml",
        "[package]\nname = \"i1_pkg\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "src/util.emet",
        "\
pub helper :: Int -> Int
helper x = x + 1
",
    );
    ws.write(
        "src/dead.emet",
        "\
pub decoy :: Int -> Int
decoy x = x * 2
",
    );
    ws.write(
        "src/main.emet",
        "\
import package::util
import package::dead

useShadow :: Int -> Int
useShadow decoy = decoy + 1

main :: Int
main = helper (useShadow 5)
",
    );

    let pkg_bag = lint_project_dir(ws.path());
    let pkg_e07101: Vec<_> = pkg_bag
        .resolve()
        .into_iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E07101"))
        .collect();
    assert_eq!(
        pkg_e07101.len(),
        1,
        "expected E07101 only for `package::dead`, got: {pkg_e07101:?}"
    );
    assert!(pkg_e07101[0].message().contains("dead"));
}

#[test]
fn adr0020_i2_unused_private_decls_e07103_pub_main_and_explain() {
    let src = "\
privateUnused :: Int -> Int
privateUnused x = x + 1

selfRecursiveUnused :: Int -> Int
selfRecursiveUnused 0 = 0
selfRecursiveUnused n = selfRecursiveUnused (n - 1)

privateUsed :: Int -> Int
privateUsed x = x + 2

pub pubUnused :: Int -> Int
pubUnused x = x + 3

pub(package) pkgUnused :: Int -> Int
pkgUnused x = x + 4

data UnusedData = UnusedCtor Int

data UsedData = UsedCtor { usedField :: Int }

type UnusedAlias = Int

type UsedAlias = Int

class UnusedClass a where {
  unusedMethod :: a -> Int
}

class UsedClass a where {
  usedMethod :: a -> Int
}

instance UsedClass Int where {
  usedMethod x = x
}

effect UnusedEff {
  unusedOp :: Unit -> Int
}

effect UsedEff {
  usedOp :: Unit -> Int
}

myTest :: TestTree
myTest = testCase \"ok\" (assertEqual \"eq\" 1 1)

helperForMain :: UsedAlias -> UsedData -> Int
helperForMain a d = privateUsed a + d.usedField + usedMethod 1 + handle (perform UsedEff.usedOp ()) with {
  return r -> r
  usedOp () -> resume 0
}

main :: Int
main = helperForMain 1 (UsedCtor { usedField = 5 })
";

    let bag = lint_source("decls.emet", src);
    let diags = bag.resolve();
    let e07103: Vec<_> = diags
        .iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E07103"))
        .collect();
    let messages: Vec<&str> = e07103.iter().map(|d| d.message()).collect();

    assert_eq!(
        e07103.len(),
        6,
        "expected E07103 for 6 unused private decls, got: {messages:?}"
    );
    for expected_name in [
        "privateUnused",
        "selfRecursiveUnused",
        "UnusedData",
        "UnusedAlias",
        "UnusedClass",
        "UnusedEff",
    ] {
        assert!(
            messages.iter().any(|m| m.contains(expected_name)),
            "expected E07103 for `{expected_name}`, got: {messages:?}"
        );
    }
    for exempt_name in [
        "privateUsed",
        "pubUnused",
        "pkgUnused",
        "UsedData",
        "UsedAlias",
        "UsedClass",
        "UsedEff",
        "myTest",
        "main",
    ] {
        assert!(
            !messages.iter().any(|m| m.contains(exempt_name)),
            "unexpected E07103 for `{exempt_name}`, got: {messages:?}"
        );
    }

    // Check 1:1 explain registration for E07103.
    let reg = DiagnosticRegistry::builtin();
    assert!(
        reg.get(DiagnosticCode::from_static("E07103")).is_some(),
        "E07103 must be registered in DiagnosticRegistry::builtin()"
    );
    let explain = run_explain(reg, &["E07103".to_owned()]);
    assert_eq!(explain.exit_code, 0);
    assert!(explain.stdout.contains("E07103"));
}

#[test]
fn adr0020_i3_emet_toml_cross_module_lint_and_deterministic_sort() {
    // 1. Orphan type class instance (E02113) + visibility violation (E03002) + per-file lints.
    let ws = TempWorkspace::new("i3-cross");
    ws.write(
        "emet.toml",
        "[package]\nname = \"i3_cross\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "src/cls.emet",
        "\
pub class MyShow a where {
  myShow :: a -> String
}
",
    );
    ws.write(
        "src/ty.emet",
        "\
pub data Tag = Tag

secretHelper :: Int -> Int
secretHelper x = x
",
    );
    ws.write(
        "src/main.emet",
        "\
import package::cls
import package::ty::{secretHelper}
import std::Map

instance MyShow Tag where {
  myShow Tag = \"Tag\"
}

bad :: Int -> Int
bad unused = secretHelper 1

main :: String
main = \"ok\"
",
    );

    let root_str = ws.path().to_str().expect("utf8");
    let src_str = ws.path().join("src").to_string_lossy().into_owned();
    let (code1, out1, err1) = run_cli_captured(&["lint", "--format", "json", root_str]);
    let (code2, out2, err2) = run_cli_captured(&["lint", "--format", "json", &src_str]);
    assert_eq!(code1, 1, "cross-module errors must exit 1");
    assert_eq!(code2, 1);
    assert!(out1.is_empty());
    assert!(out2.is_empty());
    assert_eq!(
        err1, err2,
        "lint output must be deterministic regardless of entry subdir"
    );

    let mut codes = BTreeSet::new();
    for line in err1.lines() {
        let val = parse_json(line).expect("json line");
        let code = val
            .get("code")
            .and_then(JsonValue::as_str)
            .expect("code string");
        codes.insert(code.to_owned());
    }
    assert!(
        codes.contains("E02113"),
        "expected E02113 in {codes:?}, raw err1:\n{err1}"
    );
    assert!(codes.contains("E03002"), "expected E03002 in {codes:?}");
    assert!(codes.contains("E07101"), "expected E07101 in {codes:?}");
    assert!(codes.contains("E07102"), "expected E07102 in {codes:?}");
    assert!(codes.contains("E07103"), "expected E07103 in {codes:?}");

    // 2. Module cycle (E03001) alongside per-file lint warnings.
    let cyc_ws = TempWorkspace::new("i3-cycle");
    cyc_ws.write(
        "emet.toml",
        "[package]\nname = \"i3_cycle\"\nversion = \"0.1.0\"\n",
    );
    cyc_ws.write(
        "src/a.emet",
        "\
import package::b
pub fa :: Int -> Int
fa unused = fb 1
",
    );
    cyc_ws.write(
        "src/b.emet",
        "\
import package::a
pub fb :: Int -> Int
fb x = fa x
",
    );
    cyc_ws.write(
        "src/main.emet",
        "\
import package::a
main :: Int
main = fa 1
",
    );

    let (cyc_code, cyc_out, cyc_err) =
        run_cli_captured(&["lint", cyc_ws.path().to_str().expect("utf8")]);
    assert_eq!(cyc_code, 1, "cycle must exit 1");
    assert!(cyc_out.is_empty());
    assert!(cyc_err.contains("E03001"), "expected E03001 in {cyc_err}");
    assert!(cyc_err.contains("E07102"), "expected E07102 in {cyc_err}");
}

#[test]
fn adr0020_i4_standalone_lint_compat_deny_warnings_and_no_notices_exit_codes() {
    let ws = TempWorkspace::new("i4-standalone");
    ws.write(
        "Sample.emet",
        "\
import std::Map

f :: Int -> Int
f unusedParam = 1
  where {
    deadLocal = 99
  }

main :: Int
main = f 10
",
    );
    let file_path = ws.path().join("Sample.emet");
    let file_str = file_path.to_str().expect("utf8");

    // Warnings + notice without --deny warnings -> exit 0.
    let (c_default, out_default, err_default) = run_cli_captured(&["lint", file_str]);
    assert_eq!(c_default, 0);
    assert!(out_default.is_empty());
    assert!(err_default.contains("E07101"));
    assert!(err_default.contains("E07102"));
    assert!(err_default.contains("E02109"));

    // --no-notices suppresses E02109 notice while keeping warnings and exit 0.
    let (c_no_notice, _, err_no_notice) = run_cli_captured(&["lint", "--no-notices", file_str]);
    assert_eq!(c_no_notice, 0);
    assert!(!err_no_notice.contains("E02109"));
    assert!(err_no_notice.contains("E07101"));
    assert!(err_no_notice.contains("E07102"));

    // --deny warnings exits 1 when warnings exist.
    let (c_deny, _, _) = run_cli_captured(&["lint", "--deny", "warnings", file_str]);
    assert_eq!(c_deny, 1);

    // Clean standalone file exits 0 even with --deny warnings.
    ws.write(
        "Clean.emet",
        "\
main :: Int
main = 1 + 2
",
    );
    let clean_str = ws.path().join("Clean.emet").to_string_lossy().into_owned();
    let (c_clean, _, err_clean) = run_cli_captured(&["lint", "--deny", "warnings", &clean_str]);
    assert_eq!(c_clean, 0, "unexpected lint output: {err_clean}");
    assert!(err_clean.is_empty());

    // Invalid CLI arguments exit 2.
    let (c_bad_flag, _, _) = run_cli_captured(&["lint", "--unknown-flag"]);
    assert_eq!(c_bad_flag, 2);
    let (c_missing, _, _) = run_cli_captured(&["lint", "/nonexistent/emet_missing_file.emet"]);
    assert_eq!(c_missing, 2);
}

#[test]
fn adr0020_a1_scope_resolver_and_detailed_lint_regressions() {
    let src = "\
import std::List

privateHelper :: Int -> Int
privateHelper n = n + 1

calc :: Int -> Int -> Int
calc 0 y
  | y > 0 = helper y
  | otherwise = 0
  where {
    helper :: Int -> Int
    helper z = privateHelper z
  }
calc x y = case x of {
  0 -> y
  x -> x + 1
}

main :: Int
main = calc 0 5 + List.length [1, 2]
";
    let mut parse_bag = emet::diagnostic::DiagnosticBag::new();
    let module = parse_module("a1.emet", src, &mut parse_bag).expect("parse");
    assert!(!parse_bag.has_errors(false));

    let mod_id = ModuleId::root(PackageOrigin::Current);
    let index = resolve_module_scope(&mod_id, Some(src), &module, &BTreeMap::new());

    // Every local binder in `calc` (`y`, `z`, `x`, `y`, `x` in case) is referenced.
    let unused = index.unused_local_binders();
    assert!(
        unused.is_empty(),
        "expected no unused binders in `calc`, got: {unused:?}"
    );

    // Test directly with a dedicated shadowing + unreachable + unused where case.
    let reg_src = "\
dupWhere :: Int -> Int
dupWhere x = case x of {
  _ -> 1
  0 -> 2
}
  where {
    unusedW = 10
  }

main :: Int
main = dupWhere 3
";
    let reg_bag = lint_source("reg.emet", reg_src);
    let reg_codes: BTreeSet<String> = reg_bag
        .resolve()
        .iter()
        .map(|d| d.code().as_str().to_owned())
        .collect();
    assert!(
        reg_codes.contains("E07100"),
        "E07100 missing: {reg_codes:?}"
    );
    assert!(
        reg_codes.contains("E02109"),
        "E02109 missing: {reg_codes:?}"
    );

    // Verify ScopeTarget variants on `index`.
    assert!(
        index
            .refs
            .iter()
            .any(|r| matches!(r.target, ScopeTarget::Local(_)))
    );
    assert!(index.refs.iter().any(|r| matches!(
        &r.target,
        ScopeTarget::TopLevel(m, Namespace::Value, name) if *m == mod_id && name == "privateHelper"
    )));
    assert!(
        index
            .binders
            .iter()
            .any(|b| b.kind == BinderKind::WhereBinding && b.name == "helper")
    );
    assert!(
        index
            .binders
            .iter()
            .any(|b| b.kind == BinderKind::CasePattern && b.name == "x")
    );
    assert!(
        !index.imports.is_empty() && index.imports[0].is_used(),
        "List.length must mark std::List import as used"
    );

    let _ = ExportedModuleSymbols::from_module(Some(&mod_id), &module);
}

#[test]
fn adr0020_a2_cli_json_output_and_multi_module_package_lint() {
    let ws = TempWorkspace::new("a2-clean-pkg");
    ws.write(
        "emet.toml",
        "[package]\nname = \"clean_pkg\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "src/math.emet",
        "\
pub data Pair = Pair { pub fstVal :: Int, pub sndVal :: Int }

pub(package) sumPair :: Pair -> Int
sumPair p = p.fstVal + p.sndVal
",
    );
    ws.write(
        "src/main.emet",
        "\
import package::math

main :: Int
main = sumPair (Pair { fstVal = 10, sndVal = 32 })
",
    );

    let (code, out, err) = run_cli_captured(&[
        "lint",
        "--deny",
        "warnings",
        "--format",
        "json",
        ws.path().to_str().expect("utf8"),
    ]);
    assert_eq!(code, 0, "clean package must exit 0, got stderr: {err}");
    assert!(out.is_empty());
    assert!(err.is_empty(), "expected no diagnostics, got: {err}");

    // Now add an unused private decl and verify JSON output structure.
    ws.write(
        "src/math.emet",
        "\
pub data Pair = Pair { pub fstVal :: Int, pub sndVal :: Int }

pub(package) sumPair :: Pair -> Int
sumPair p = p.fstVal + p.sndVal

unusedInMath :: Int -> Int
unusedInMath x = x
",
    );
    let (w_code, w_out, w_err) = run_cli_captured(&[
        "lint",
        "--deny",
        "warnings",
        "--format",
        "json",
        ws.path().to_str().expect("utf8"),
    ]);
    assert_eq!(w_code, 1);
    assert!(w_out.is_empty());
    let lines: Vec<&str> = w_err.lines().collect();
    assert_eq!(lines.len(), 1, "expected 1 warning line, got: {w_err}");
    let parsed = parse_json(lines[0]).expect("valid json");
    assert_eq!(
        parsed.get("code").and_then(JsonValue::as_str),
        Some("E07103")
    );
    assert_eq!(
        parsed.get("severity").and_then(JsonValue::as_str),
        Some(Severity::Warning.as_str())
    );
}

#[test]
fn adr0020_a3_explain_all_codes_and_lint_invariants() {
    let reg = DiagnosticRegistry::builtin();
    for code in ["E02109", "E07100", "E07101", "E07102", "E07103"] {
        let dc = DiagnosticCode::parse(code).expect("valid code");
        assert!(reg.get(dc).is_some(), "missing {code} in explain");
    }

    let (code, out, err) = run_cli_captured(&["explain", "E07103"]);
    assert_eq!(code, 0);
    assert!(err.is_empty());
    assert!(out.contains("E07103"));
    assert!(out.contains("Unused private top-level declaration"));
}
