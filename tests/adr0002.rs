use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::diagnostic::DiagnosticCode;
use emet::explain::DiagnosticRegistry;
use emet::manifest::{EmetManifest, find_manifest_root, parse_toml};
use emet::module::{ModuleId, PackageOrigin, Visibility, resolve_project_from_dir};

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("emet-adr0002-{label}-{}-{id}", std::process::id()));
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

fn codes_of(diags: &[emet::diagnostic::Diagnostic]) -> Vec<String> {
    diags.iter().map(|d| d.code().to_string()).collect()
}

fn has_code(diags: &[emet::diagnostic::Diagnostic], code: &str) -> bool {
    codes_of(diags).iter().any(|c| c == code)
}

fn assert_all_codes_registered(diags: &[emet::diagnostic::Diagnostic]) {
    let registry = DiagnosticRegistry::builtin();
    for d in diags {
        assert!(
            registry.get(d.code()).is_some(),
            "diagnostic code {} must exist in DiagnosticRegistry::builtin()",
            d.code()
        );
    }
}

#[test]
fn adr0002_i1_two_module_cycle_and_self_import_are_compile_errors() {
    // Self-reference: A -> A
    let self_ws = TempWorkspace::new("self-cycle");
    self_ws.write(
        "emet.toml",
        "[package]\nname = \"self_cycle\"\nversion = \"0.1.0\"\n",
    );
    self_ws.write("src/main.emet", "import package::a\n");
    self_ws.write("src/a.emet", "import package::a\npub x :: Int\nx = 1\n");

    let self_res = resolve_project_from_dir(self_ws.path());
    let self_diags = self_res.diagnostics.resolve();
    assert_all_codes_registered(&self_diags);
    assert!(
        self_res.diagnostics.has_errors(false),
        "self-import must fail with cycle error"
    );
    assert!(
        has_code(&self_diags, "E03001"),
        "expected E03001 in {self_diags:?}"
    );
    let self_cycle_diag = self_diags
        .iter()
        .find(|d| d.code() == DiagnosticCode::from_static("E03001"))
        .expect("E03001 diagnostic");
    assert!(
        self_cycle_diag
            .message()
            .contains("package::a -> package::a"),
        "unexpected cycle message: {}",
        self_cycle_diag.message()
    );

    // Mutual 2-module cycle: A -> B -> A
    let two_ws = TempWorkspace::new("two-cycle");
    two_ws.write(
        "emet.toml",
        "[package]\nname = \"two_cycle\"\nversion = \"0.1.0\"\n",
    );
    two_ws.write("src/main.emet", "import package::a\n");
    two_ws.write("src/a.emet", "import package::b\npub fa :: Int\nfa = 1\n");
    two_ws.write("src/b.emet", "import package::a\npub fb :: Int\nfb = 2\n");

    let two_res = resolve_project_from_dir(two_ws.path());
    let two_diags = two_res.diagnostics.resolve();
    assert_all_codes_registered(&two_diags);
    assert!(two_res.diagnostics.has_errors(false));
    let two_cycle_diag = two_diags
        .iter()
        .find(|d| d.code() == DiagnosticCode::from_static("E03001"))
        .expect("E03001 diagnostic");
    assert!(
        two_cycle_diag
            .message()
            .contains("package::a -> package::b -> package::a"),
        "unexpected 2-cycle message: {}",
        two_cycle_diag.message()
    );
}

#[test]
fn adr0002_i2_resolves_identically_from_different_working_directories() {
    // Boundary: valid emet.toml + acyclic 2 modules (pub ref) succeeds from root and subdirs.
    let ws = TempWorkspace::new("cwd-independent");
    ws.write(
        "emet.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    ws.write(
        "src/main.emet",
        "import package::util::{greet}\nmain :: Int\nmain = greet\n",
    );
    ws.write("src/util.emet", "pub greet :: Int\ngreet = 42\n");
    ws.write("src/nested/deep/placeholder.txt", "marker\n");

    let from_root = resolve_project_from_dir(ws.path());
    let from_src = resolve_project_from_dir(&ws.path().join("src"));
    let from_deep = resolve_project_from_dir(&ws.path().join("src/nested/deep"));

    assert!(
        !from_root.diagnostics.has_errors(false),
        "{:?}",
        from_root.diagnostics.resolve()
    );
    assert_eq!(from_root.manifest_root, from_src.manifest_root);
    assert_eq!(from_root.manifest_root, from_deep.manifest_root);
    assert_eq!(from_root.manifest, from_src.manifest);
    assert_eq!(from_root.manifest, from_deep.manifest);
    assert_eq!(from_root.graph, from_src.graph);
    assert_eq!(from_root.graph, from_deep.graph);
    assert_eq!(from_root.topological_order, from_src.topological_order);
    assert_eq!(from_root.topological_order, from_deep.topological_order);
    assert_eq!(
        from_root.diagnostics.resolve(),
        from_deep.diagnostics.resolve()
    );

    // Boundary: missing emet.toml stops with configuration error (E03003).
    let no_manifest = TempWorkspace::new("no-manifest");
    no_manifest.write("src/main.emet", "x :: Int\nx = 1\n");
    let missing_root = find_manifest_root(&no_manifest.path().join("src"));
    let err_bag = missing_root.expect_err("must fail when emet.toml is missing");
    let diags = err_bag.resolve();
    assert_all_codes_registered(&diags);
    assert!(has_code(&diags, "E03003"));

    let missing_res = resolve_project_from_dir(&no_manifest.path().join("src"));
    assert!(missing_res.diagnostics.has_errors(false));
    assert!(has_code(&missing_res.diagnostics.resolve(), "E03003"));
}

#[test]
fn adr0002_i3_rejects_private_and_out_of_scope_pub_access() {
    let ws = TempWorkspace::new("visibility");

    // External dependency package `dep_lib` with `pub` and `pub(package)` items.
    ws.write(
        "dep_lib/emet.toml",
        "[package]\nname = \"dep_lib\"\nversion = \"0.1.0\"\nentry = \"src/lib.emet\"\n",
    );
    ws.write(
        "dep_lib/src/lib.emet",
        "\
pub api_fn :: Int
api_fn = 10

pub(package) internal_pkg_fn :: Int
internal_pkg_fn = 20
",
    );

    // Root package `app` testing sibling private access, pub(super), pub(in ...), records, and pub(package) cross-pkg.
    ws.write(
        "app/emet.toml",
        "\
[package]
name = \"app\"
version = \"0.1.0\"

[dependencies]
dep_lib = { path = \"../dep_lib\" }
",
    );
    ws.write(
        "app/src/main.emet",
        "\
import package::alpha
import package::beta
import package::parent
import package::parent::child
import dep_lib::{api_fn, internal_pkg_fn}

main :: Int
main = api_fn
",
    );
    ws.write(
        "app/src/alpha.emet",
        "\
secret :: Int
secret = 99

pub(package) pkg_helper :: Int
pkg_helper = 7

pub data Book = Book { pub title :: String, pages :: Int }
",
    );
    // Sibling `beta` tries to access `alpha::secret` (private) and private field `pages` of `Book`.
    ws.write(
        "app/src/beta.emet",
        "\
import package::alpha::{secret, pkg_helper, Book}

bad_ref :: Int
bad_ref = secret

ok_pkg :: Int
ok_pkg = pkg_helper

bad_book :: Book
bad_book = Book { title = \"Emet\", pages = 100 }
",
    );
    // `parent` accesses `child::for_super` (`pub(super)`) -> allowed!
    // `parent` also accesses `parent::sub::scoped` (`pub(in package::parent)`) -> allowed!
    ws.write(
        "app/src/parent/mod.emet",
        "\
import package::parent::child::{for_super}
import package::parent::sub::inner::{scoped_fn}

ok_super :: Int
ok_super = for_super + scoped_fn
",
    );
    ws.write(
        "app/src/parent/child.emet",
        "\
pub(super) for_super :: Int
for_super = 1
",
    );
    ws.write(
        "app/src/parent/sub/mod.emet",
        "import package::parent::sub::inner\n",
    );
    ws.write(
        "app/src/parent/sub/inner.emet",
        "\
pub(in package::parent) scoped_fn :: Int
scoped_fn = 2
",
    );
    // `outsider` tries to access `parent::child::for_super` and `parent::sub::inner::scoped_fn` -> rejected!
    ws.write(
        "app/src/outsider.emet",
        "\
import package::parent::child::{for_super}
import package::parent::sub::inner::{scoped_fn}
",
    );

    let res = resolve_project_from_dir(&ws.path().join("app"));
    let diags = res.diagnostics.resolve();
    assert_all_codes_registered(&diags);
    assert!(res.diagnostics.has_errors(false));

    let vis_errors: Vec<_> = diags
        .iter()
        .filter(|d| d.code() == DiagnosticCode::from_static("E03002"))
        .collect();

    // Expected E03002 errors:
    // 1. `app/src/main.emet`: `dep_lib::internal_pkg_fn` (pub(package) from external package)
    // 2. `app/src/beta.emet`: `alpha::secret` (private from sibling)
    // 3. `app/src/beta.emet`: `Book.pages` (private record field constructed from sibling)
    // 4. `app/src/outsider.emet`: `for_super` (pub(super) outside parent subtree)
    // 5. `app/src/outsider.emet`: `scoped_fn` (pub(in package::parent) outside parent subtree)
    assert!(
        vis_errors.len() >= 5,
        "expected at least 5 visibility errors, got {}: {vis_errors:#?}",
        vis_errors.len()
    );

    // Ensure allowed accesses did NOT produce errors:
    assert!(
        !vis_errors
            .iter()
            .any(|d| d.span().file == "src/parent/mod.emet"),
        "parent accessing pub(super) and pub(in package::parent) must be accepted: {vis_errors:#?}"
    );
    assert!(
        !vis_errors
            .iter()
            .any(|d| d.message().contains("api_fn") || d.message().contains("pkg_helper")),
        "pub and same-package pub(package) must be accepted: {vis_errors:#?}"
    );

    // Reject `pub(crate)` explicitly (Rust-style in Emet uses `pub(package)`).
    assert!(Visibility::parse("pub(crate)").is_err());
    assert!(Visibility::parse("pub(package)").is_ok());
    assert!(Visibility::parse("pub(super)").is_ok());
    assert!(Visibility::parse("pub(in package::a)").is_ok());
}

#[test]
fn adr0002_a1_detects_invalid_manifest_and_resolves_entry_from_valid_manifest() {
    // 1. TOML syntax errors (E03004)
    let bad_syntax = parse_toml("emet.toml", "[package\nname = \"unterminated\n");
    let syntax_diags = bad_syntax
        .expect_err("invalid TOML syntax must error")
        .resolve();
    assert_all_codes_registered(&syntax_diags);
    assert!(has_code(&syntax_diags, "E03004"));

    // 2. Schema errors: missing required keys, unknown keys, wrong types (E03005)
    let bad_schema = EmetManifest::parse(
        "emet.toml",
        "\
[package]
name = \"\"
edition = 2024
unknown_pkg_key = true

[unknown_section]
foo = 1
",
    );
    let schema_diags = bad_schema
        .expect_err("invalid manifest schema must error")
        .resolve();
    assert_all_codes_registered(&schema_diags);
    assert!(
        schema_diags
            .iter()
            .all(|d| d.code() == DiagnosticCode::from_static("E03005")),
        "expected E03005 schema errors: {schema_diags:#?}"
    );
    // Must collect multiple independent errors without stopping at the first:
    // empty name, missing version, wrong type for edition, unknown_pkg_key, unknown_section.
    assert!(schema_diags.len() >= 4, "got: {schema_diags:#?}");

    // 3. Valid manifest with comments, arrays/tables, custom entry, targets, dependencies, test config.
    let ws = TempWorkspace::new("valid-manifest");
    ws.write(
        "emet.toml",
        "\
# Project manifest for Emet
[package]
name = \"hello_emet\"
version = \"0.2.1\"
edition = \"2024\"
entry = \"app/boot.emet\"

[targets]
default = \"wasm32-wasip1\"
tail_call = true
opt = true

[dependencies]
json = \"1.0.0\"

[test]
jobs = 4
seed = 12345
timings_file = \"target/emet/test-timings.bin\"
doctests = true
",
    );
    ws.write("app/boot.emet", "pub start :: Int\nstart = 0\n");

    let res = resolve_project_from_dir(ws.path());
    assert!(
        !res.diagnostics.has_errors(false),
        "valid manifest must succeed: {:?}",
        res.diagnostics.resolve()
    );
    assert_eq!(res.manifest.package.name, "hello_emet");
    assert_eq!(res.manifest.package.version, "0.2.1");
    assert_eq!(res.manifest.package.edition.as_deref(), Some("2024"));
    assert_eq!(res.manifest.entry_relative_path(), "app/boot.emet");
    assert_eq!(
        res.manifest.targets.default.as_deref(),
        Some("wasm32-wasip1")
    );
    assert_eq!(res.manifest.test.jobs, Some(4));
    assert_eq!(res.manifest.test.seed, Some(12345));
    assert_eq!(res.entry_module, ModuleId::root(PackageOrigin::Current));
    assert!(
        res.graph
            .contains_module(&ModuleId::root(PackageOrigin::Current))
    );
}

#[test]
fn adr0002_a2_resolves_package_submodules_and_standard_library() {
    let ws = TempWorkspace::new("submodules-and-std");
    ws.write(
        "emet.toml",
        "[package]\nname = \"stdlib_user\"\nversion = \"0.1.0\"\n",
    );
    ws.write(
        "src/main.emet",
        "\
import std::Prelude
import std::List
import std::Test::Assert
import package::math
import package::io_helpers::format

main :: Int
main = 1
",
    );
    ws.write(
        "src/math.emet",
        "\
import self::arith::{add_one}
pub calc :: Int -> Int
calc x = add_one x
",
    );
    ws.write(
        "src/math/arith.emet",
        "\
pub add_one :: Int -> Int
add_one x = x + 1
",
    );
    ws.write("src/io_helpers/mod.emet", "import super::math\n");
    ws.write(
        "src/io_helpers/format.emet",
        "\
import super::super::math::arith
pub fmt_val :: Int -> Int
fmt_val x = x
",
    );

    let res = resolve_project_from_dir(ws.path());
    let diags = res.diagnostics.resolve();
    assert!(
        !res.diagnostics.has_errors(false),
        "valid submodules and std imports must resolve cleanly: {diags:#?}"
    );

    // Check resolved modules exist in graph
    let math_id = ModuleId::new(PackageOrigin::Current, vec!["math".into()]);
    let arith_id = ModuleId::new(PackageOrigin::Current, vec!["math".into(), "arith".into()]);
    let fmt_id = ModuleId::new(
        PackageOrigin::Current,
        vec!["io_helpers".into(), "format".into()],
    );
    let std_list = ModuleId::new(PackageOrigin::Std, vec!["List".into()]);
    let std_test_assert = ModuleId::new(PackageOrigin::Std, vec!["Test".into(), "Assert".into()]);

    assert!(res.graph.contains_module(&math_id));
    assert!(res.graph.contains_module(&arith_id));
    assert!(res.graph.contains_module(&fmt_id));
    assert!(res.graph.contains_module(&std_list));
    assert!(res.graph.contains_module(&std_test_assert));

    // Topological order must place dependencies before dependents
    let order = res
        .topological_order
        .as_ref()
        .expect("acyclic graph has topological order");
    let pos_arith = order
        .iter()
        .position(|m| m == &arith_id)
        .expect("arith in order");
    let pos_math = order
        .iter()
        .position(|m| m == &math_id)
        .expect("math in order");
    let pos_root = order
        .iter()
        .position(|m| m == &ModuleId::root(PackageOrigin::Current))
        .expect("root in order");
    assert!(pos_arith < pos_math);
    assert!(pos_math < pos_root);

    // Unknown std module must report E03006
    let bad_std = TempWorkspace::new("bad-std");
    bad_std.write(
        "emet.toml",
        "[package]\nname = \"bad_std\"\nversion = \"0.1.0\"\n",
    );
    bad_std.write("src/main.emet", "import std::NoSuchModule\n");
    let bad_res = resolve_project_from_dir(bad_std.path());
    assert!(bad_res.diagnostics.has_errors(false));
    assert!(has_code(&bad_res.diagnostics.resolve(), "E03006"));
}

#[test]
fn adr0002_a3_detects_and_reports_three_module_cycle_path() {
    let ws = TempWorkspace::new("three-cycle");
    ws.write(
        "emet.toml",
        "[package]\nname = \"three_cycle\"\nversion = \"0.1.0\"\n",
    );
    ws.write("src/main.emet", "import package::alpha\n");
    ws.write(
        "src/alpha.emet",
        "import package::beta\npub a :: Int\na = 1\n",
    );
    ws.write(
        "src/beta.emet",
        "import package::gamma\npub b :: Int\nb = 2\n",
    );
    ws.write(
        "src/gamma.emet",
        "import package::alpha\npub c :: Int\nc = 3\n",
    );

    let res = resolve_project_from_dir(ws.path());
    let diags = res.diagnostics.resolve();
    assert_all_codes_registered(&diags);
    assert!(res.diagnostics.has_errors(false));
    assert!(res.topological_order.is_none());

    let cycle_diag = diags
        .iter()
        .find(|d| d.code() == DiagnosticCode::from_static("E03001"))
        .expect("E03001 cycle error must be reported");
    assert!(
        cycle_diag
            .message()
            .contains("package::alpha -> package::beta -> package::gamma -> package::alpha"),
        "cycle path must be reported deterministically: {}",
        cycle_diag.message()
    );
    assert!(
        !cycle_diag.related().is_empty(),
        "related spans should point to participating cycle edges"
    );
}

#[test]
fn adr0002_i1_i2_i3_boundary_edge_cases_and_determinism() {
    // 1. Non-ancestor pub(in ...), pub(super) at root, and private type in public signature.
    let vis_ws = TempWorkspace::new("vis-boundaries");
    vis_ws.write(
        "emet.toml",
        "[package]\nname = \"vis_bounds\"\nversion = \"0.1.0\"\n",
    );
    vis_ws.write(
        "src/main.emet",
        "\
import package::a
import package::b

pub(super) bad_root_super :: Int
bad_root_super = 1
",
    );
    vis_ws.write(
        "src/a.emet",
        "\
data Hidden = Hidden Int

pub leak :: Hidden -> Int
leak x = 0

pub(in package::b) wrong_ancestor :: Int
wrong_ancestor = 2
",
    );
    vis_ws.write("src/b.emet", "pub ok :: Int\nok = 3\n");

    let vis_res = resolve_project_from_dir(vis_ws.path());
    let vis_diags = vis_res.diagnostics.resolve();
    assert_all_codes_registered(&vis_diags);
    assert!(has_code(&vis_diags, "E03007"));
    assert!(has_code(&vis_diags, "E03008"));

    // 2. Ambiguous `<name>.emet` + `<name>/mod.emet` -> E03006.
    let ambig_ws = TempWorkspace::new("ambiguous");
    ambig_ws.write(
        "emet.toml",
        "[package]\nname = \"ambig\"\nversion = \"0.1.0\"\n",
    );
    ambig_ws.write("src/main.emet", "import package::dup\n");
    ambig_ws.write("src/dup.emet", "pub x :: Int\nx = 1\n");
    ambig_ws.write("src/dup/mod.emet", "pub y :: Int\ny = 2\n");
    let ambig_res = resolve_project_from_dir(ambig_ws.path());
    assert!(has_code(&ambig_res.diagnostics.resolve(), "E03006"));

    // 3. `super::` escaping root and `crate::` rejection -> E03006.
    let esc_ws = TempWorkspace::new("escape-root");
    esc_ws.write(
        "emet.toml",
        "[package]\nname = \"esc\"\nversion = \"0.1.0\"\n",
    );
    esc_ws.write(
        "src/main.emet",
        "import super::oops\nimport crate::foo\nimport undeclared_pkg::bar\n",
    );
    let esc_res = resolve_project_from_dir(esc_ws.path());
    let esc_diags = esc_res.diagnostics.resolve();
    assert_all_codes_registered(&esc_diags);
    assert_eq!(
        esc_diags
            .iter()
            .filter(|d| d.code() == DiagnosticCode::from_static("E03006"))
            .count(),
        3
    );

    // 4. TOML subset: arrays, inline tables, booleans, integers with `_`, duplicate key error.
    let parsed = parse_toml(
        "emet.toml",
        "\
[package]
name = \"toml_features\"
version = \"0.1.0\"

[targets]
supported = [\"wasm32-wasip1\", \"aarch64-apple-darwin\"]
tail_call = false

[test]
seed = 1_000_000
",
    );
    assert!(parsed.is_ok(), "{parsed:?}");

    let dup_key = parse_toml(
        "emet.toml",
        "[package]\nname = \"a\"\nname = \"b\"\nversion = \"0.1.0\"\n",
    );
    assert!(has_code(
        &dup_key.expect_err("duplicate key").resolve(),
        "E03004"
    ));
}
