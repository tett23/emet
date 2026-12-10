use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::diagnostic::{DiagnosticBag, DiagnosticCode};
use emet::eval::{HostEffectHandler, Value};
use emet::manifest::{
    EmetManifest, PackageConfig, TargetsConfig, TestConfig as ManifestTestConfig,
    find_manifest_root, parse_toml,
};
use emet::module::resolve_project_from_dir;
use emet::numeric::BigNat;
use emet::runtime::RuntimeHostHandler;
use emet::syntax::parse_module;
use emet::testing::{TestConfig, run_emet_tests};

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("emet-adr0009-{label}-{}-{id}", std::process::id()));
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

fn contains_identifier(src: &str, ident: &str) -> bool {
    src.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|tok| tok == ident)
}

#[test]
fn adr0009_i1_rejects_symlink_escape_for_read_write_and_remove() {
    let ws = TempWorkspace::new("i1_symlink");
    let sandbox = ws.path().join("sandbox");
    let outside = ws.path().join("outside");
    fs::create_dir_all(sandbox.join("sub")).expect("create sandbox/sub");
    fs::create_dir_all(outside.join("dir")).expect("create outside/dir");
    fs::write(outside.join("secret.txt"), "top-secret").expect("write secret.txt");
    fs::write(outside.join("dir/keep.txt"), "keep").expect("write keep.txt");

    symlink(outside.join("secret.txt"), sandbox.join("read_link")).expect("symlink read_link");
    symlink(outside.join("new_file.txt"), sandbox.join("dangling_link"))
        .expect("symlink dangling_link");
    symlink(outside.join("dir"), sandbox.join("dir_link")).expect("symlink dir_link");
    symlink(outside.join("dir"), sandbox.join("sub/escape_dir")).expect("symlink escape_dir");

    let host = RuntimeHostHandler::with_sandbox_root(sandbox.clone());

    assert!(
        host.handle_host_effect("File", "read", &[Value::String("read_link".to_owned())])
            .is_err(),
        "File.read through external symlink must be rejected"
    );
    assert!(
        host.handle_host_effect(
            "File",
            "readBytes",
            &[Value::String("read_link".to_owned())]
        )
        .is_err(),
        "File.readBytes through external symlink must be rejected"
    );
    assert!(
        host.handle_host_effect(
            "File",
            "write",
            &[
                Value::String("read_link".to_owned()),
                Value::String("pwned".to_owned()),
            ],
        )
        .is_err(),
        "File.write through external symlink must be rejected"
    );
    assert_eq!(
        fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "top-secret"
    );

    assert!(
        host.handle_host_effect(
            "File",
            "write",
            &[
                Value::String("dangling_link".to_owned()),
                Value::String("pwned".to_owned()),
            ],
        )
        .is_err(),
        "File.write through dangling external symlink must be rejected"
    );
    assert!(
        !outside.join("new_file.txt").exists(),
        "dangling symlink target outside sandbox must not be created"
    );

    let bytes_val = Value::Data {
        type_name: "Bytes".to_owned(),
        ctor_name: "Bytes".to_owned(),
        type_module: None,
        fields: vec![Value::List(vec![Value::Nat(BigNat::from_u64(65))])],
        field_names: None,
    };
    assert!(
        host.handle_host_effect(
            "File",
            "writeBytes",
            &[Value::String("dangling_link".to_owned()), bytes_val],
        )
        .is_err(),
        "File.writeBytes through dangling external symlink must be rejected"
    );

    assert!(
        host.handle_host_effect(
            "File",
            "write",
            &[
                Value::String("sub/escape_dir/created.txt".to_owned()),
                Value::String("pwned".to_owned()),
            ],
        )
        .is_err(),
        "File.write under symlinked directory pointing outside sandbox must be rejected"
    );
    assert!(!outside.join("dir/created.txt").exists());

    assert!(
        host.handle_host_effect("File", "remove", &[Value::String("read_link".to_owned())])
            .is_err(),
        "File.remove on external symlink must be rejected"
    );
    assert!(sandbox.join("read_link").symlink_metadata().is_ok());

    assert!(
        host.handle_host_effect("Dir", "listDir", &[Value::String("dir_link".to_owned())])
            .is_err(),
        "Dir.listDir through external symlink must be rejected"
    );
    assert!(
        host.handle_host_effect(
            "Dir",
            "createDir",
            &[Value::String("sub/escape_dir/newdir".to_owned())],
        )
        .is_err(),
        "Dir.createDir through external symlink must be rejected"
    );
    assert!(!outside.join("dir/newdir").exists());

    assert!(
        host.handle_host_effect("Dir", "removeDir", &[Value::String("dir_link".to_owned())])
            .is_err(),
        "Dir.removeDir through external symlink must be rejected"
    );
    assert!(outside.join("dir/keep.txt").is_file());

    assert!(
        host.handle_host_effect(
            "Path",
            "canonicalize",
            &[Value::String("read_link".to_owned())]
        )
        .is_err(),
        "Path.canonicalize on external symlink must be rejected"
    );

    // Valid nested leaf creation and intra-sandbox symlink remain permitted.
    host.handle_host_effect(
        "File",
        "write",
        &[
            Value::String("nested/a/b.txt".to_owned()),
            Value::String("inside-ok".to_owned()),
        ],
    )
    .expect("nested write inside sandbox must succeed");
    symlink(
        sandbox.join("nested/a/b.txt"),
        sandbox.join("good_link.txt"),
    )
    .expect("create intra-sandbox symlink");
    let read_ok = host
        .handle_host_effect("File", "read", &[Value::String("good_link.txt".to_owned())])
        .expect("intra-sandbox symlink read must succeed");
    assert_eq!(read_ok, Value::String("inside-ok".to_owned()));
}

#[test]
fn adr0009_i2_rejects_parent_traversal_absolute_path_and_external_symlink_in_manifest_entry() {
    let traversal = EmetManifest::parse(
        "emet.toml",
        "[package]\nname = \"bad\"\nversion = \"0.1.0\"\nentry = \"../../etc/passwd.emet\"\n",
    );
    assert!(traversal.is_err());

    let abs = EmetManifest::parse(
        "emet.toml",
        "[package]\nname = \"bad\"\nversion = \"0.1.0\"\nentry = \"/etc/passwd.emet\"\n",
    );
    assert!(abs.is_err());

    let ws = TempWorkspace::new("i2_entry_symlink");
    ws.write(
        "pkg/emet.toml",
        "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\nentry = \"src/escape.emet\"\n",
    );
    fs::create_dir_all(ws.path().join("pkg/src")).expect("create pkg/src");
    ws.write("outside/secret.emet", "pub leaked :: Int\nleaked = 42\n");
    symlink(
        ws.path().join("outside/secret.emet"),
        ws.path().join("pkg/src/escape.emet"),
    )
    .expect("create external entry symlink");

    let res = resolve_project_from_dir(&ws.path().join("pkg"));
    assert!(
        res.diagnostics.has_errors(false),
        "resolving package whose entry symlink escapes package root must fail"
    );

    let mut manual_manifest = EmetManifest {
        package: PackageConfig {
            name: "pkg".to_owned(),
            version: "0.1.0".to_owned(),
            edition: None,
            entry: Some("../../etc/passwd.emet".to_owned()),
        },
        targets: TargetsConfig::default(),
        dependencies: Default::default(),
        test: ManifestTestConfig::default(),
    };
    assert!(
        manual_manifest
            .resolve_entry_file(&ws.path().join("pkg"))
            .is_err(),
        "resolve_entry_file must reject `..` traversal"
    );
    manual_manifest.package.entry = Some("/etc/passwd.emet".to_owned());
    assert!(
        manual_manifest
            .resolve_entry_file(&ws.path().join("pkg"))
            .is_err(),
        "resolve_entry_file must reject absolute paths"
    );
    manual_manifest.package.entry = Some("src/escape.emet".to_owned());
    assert!(
        manual_manifest
            .resolve_entry_file(&ws.path().join("pkg"))
            .is_err(),
        "resolve_entry_file must reject symlinks escaping package root"
    );
    let _ = find_manifest_root(&ws.path().join("pkg"));
}

#[test]
fn adr0009_i3_blocks_direct_host_fs_access_from_pure_deterministic_tests() {
    let ws = TempWorkspace::new("i3_pure_fs");
    let secret_golden = ws.path().join("host_secret.golden");
    fs::write(&secret_golden, "secret-golden\n").expect("write secret golden");
    let missing_golden = ws.path().join("should_not_create.golden");

    let doc_target = ws.path().join("host_doc.emet");
    fs::write(
        &doc_target,
        "-- >>> 1 + 1\n-- 2\nhelper :: Int\nhelper = 1\n",
    )
    .expect("write host_doc.emet");

    let golden_test = ws.path().join("golden_pure_test.emet");
    let golden_src = format!(
        "\
import std::Test::Spec
import std::Test::Golden

makeOut :: Unit -> <Fail, Rand, Trace> String
makeOut () = \"secret-golden\\n\"

tests :: TestTree
tests = describe \"pure_golden\" [
  goldenVsString \"read_host\" {:?} makeOut,
  goldenVsString \"create_host\" {:?} makeOut
]
",
        secret_golden.to_str().unwrap(),
        missing_golden.to_str().unwrap(),
    );
    fs::write(&golden_test, golden_src).expect("write golden_pure_test.emet");

    let cfg = TestConfig {
        no_history: true,
        ..TestConfig::default()
    };
    let golden_outcome = run_emet_tests(&[golden_test], &cfg);
    assert_ne!(
        golden_outcome.exit_code, 0,
        "PureDeterministic goldenVsString must not access host FS: stdout={}",
        golden_outcome.stdout
    );
    assert!(
        !missing_golden.exists(),
        "PureDeterministic goldenVsString must never create files on host FS"
    );

    let diff_test = ws.path().join("golden_diff_test.emet");
    let diff_src = format!(
        "\
import std::Test::Spec
import std::Test::Golden

makeOut :: Unit -> <Fail, Rand, Trace> String
makeOut () = \"wrong\\n\"

diffFmt :: String -> String -> String
diffFmt a b = a ++ b

tests :: TestTree
tests = describe \"pure_golden_diff\" [
  goldenVsStringDiff \"read_host_diff\" {:?} diffFmt makeOut
]
",
        secret_golden.to_str().unwrap(),
    );
    fs::write(&diff_test, diff_src).expect("write golden_diff_test.emet");
    let diff_outcome = run_emet_tests(&[diff_test], &cfg);
    assert_ne!(
        diff_outcome.exit_code, 0,
        "PureDeterministic goldenVsStringDiff must not access host FS"
    );

    let doc_test = ws.path().join("docfile_test.emet");
    let doc_src = format!(
        "\
import std::Test::Doc

tests :: TestTree
tests = doctestFile {:?}
",
        doc_target.to_str().unwrap(),
    );
    fs::write(&doc_test, doc_src).expect("write docfile_test.emet");
    let doc_outcome = run_emet_tests(&[doc_test], &cfg);
    assert_ne!(
        doc_outcome.exit_code, 0,
        "PureDeterministic doctestFile must not read host FS: stdout={}",
        doc_outcome.stdout
    );

    // Exhaustive depth near usize::MAX must saturate cleanly without overflow panic.
    let exh_max_test = ws.path().join("exh_max_test.emet");
    let exh_max_src = format!(
        "\
import std::Test::Prop::Exhaustive
import std::Test::Assert

checkBool :: Bool -> <Fail, Rand, Trace> Unit
checkBool _ = assertBool \"ok\" True

tests :: TestTree
tests = exhaustiveDepth {} \"max_depth\" tiersBool checkBool
",
        usize::MAX
    );
    fs::write(&exh_max_test, exh_max_src).expect("write exh_max_test.emet");
    let exh_outcome = run_emet_tests(&[exh_max_test], &cfg);
    assert_eq!(
        exh_outcome.exit_code, 0,
        "exhaustiveDepth with usize::MAX must saturate without panic: stderr={}",
        exh_outcome.stderr
    );
}

#[test]
fn adr0009_i4_stops_deeply_nested_toml_and_emet_syntax_with_depth_error() {
    let deep_toml_arr = format!(
        "[package]\nname = \"deep\"\nversion = \"0.1.0\"\n[targets]\nsupported = {}{}\n",
        "[".repeat(129),
        "]".repeat(129)
    );
    let toml_res = parse_toml("emet.toml", &deep_toml_arr);
    let toml_diags = toml_res
        .expect_err("TOML array nesting depth 129 must be rejected")
        .resolve();
    assert!(
        toml_diags
            .iter()
            .any(|d| d.code() == DiagnosticCode::from_static("E03004")),
        "expected E03004, got {toml_diags:?}"
    );

    let deep_expr = format!("x :: Int\nx = {}1{}\n", "(".repeat(257), ")".repeat(257));
    let mut expr_bag = DiagnosticBag::new();
    let _ = parse_module("deep_expr.emet", &deep_expr, &mut expr_bag);
    assert!(
        expr_bag.has_errors(false),
        "Emet expression nesting depth 257 must emit syntax diagnostic error"
    );

    let deep_ty = format!("x :: {}Int{}\nx = 1\n", "(".repeat(257), ")".repeat(257));
    let mut ty_bag = DiagnosticBag::new();
    let _ = parse_module("deep_ty.emet", &deep_ty, &mut ty_bag);
    assert!(
        ty_bag.has_errors(false),
        "Emet type nesting depth 257 must emit syntax diagnostic error"
    );
}

#[test]
fn adr0009_a1_path_containment_and_test_boundary_preserve_existing_functionality() {
    let ws = TempWorkspace::new("a1_compat");
    ws.write(
        "pkg/emet.toml",
        "[package]\nname = \"ok_pkg\"\nversion = \"0.1.0\"\nentry = \"app/boot.emet\"\n",
    );
    ws.write("pkg/app/boot.emet", "pub main :: Int\nmain = 7\n");

    let res = resolve_project_from_dir(&ws.path().join("pkg"));
    assert!(
        !res.diagnostics.has_errors(false),
        "valid entry inside package root must resolve cleanly: {:?}",
        res.diagnostics.resolve()
    );

    let sandbox = ws.path().join("sandbox");
    fs::create_dir_all(&sandbox).expect("create sandbox");
    let host = RuntimeHostHandler::with_sandbox_root(sandbox.clone());
    host.handle_host_effect(
        "File",
        "write",
        &[
            Value::String("sub/ok.txt".to_owned()),
            Value::String("hello".to_owned()),
        ],
    )
    .expect("write inside sandbox");
    let read_back = host
        .handle_host_effect("File", "read", &[Value::String("sub/ok.txt".to_owned())])
        .expect("read inside sandbox");
    assert_eq!(read_back, Value::String("hello".to_owned()));

    let golden_ref = ws.path().join("ok.golden");
    let golden_out = ws.path().join("ok.out");
    fs::write(&golden_ref, "ok\n").expect("write ok.golden");
    let host_test = ws.path().join("host_golden.emet");
    let host_src = format!(
        "\
import std::Test::Spec
import std::Test::Golden

writeActual :: Unit -> <Fail, Rand, Trace, File, Dir, Path> Unit
writeActual () = perform File.write {:?} \"ok\\n\"

tests :: TestTree
tests = describe \"host_ok\" [
  goldenVsFile \"golden_file\" {:?} {:?} writeActual
]
",
        golden_out.to_str().unwrap(),
        golden_ref.to_str().unwrap(),
        golden_out.to_str().unwrap(),
    );
    fs::write(&host_test, host_src).expect("write host_golden.emet");
    let outcome = run_emet_tests(
        &[host_test],
        &TestConfig {
            no_history: true,
            ..TestConfig::default()
        },
    );
    assert_eq!(
        outcome.exit_code, 0,
        "HostEffects goldenVsFile must continue to succeed: stdout={}\nstderr={}",
        outcome.stdout, outcome.stderr
    );
}

#[test]
fn adr0009_a2_accepts_nesting_at_limit_and_rejects_above_limit() {
    // TOML boundary: depth 128 accepted, depth 129 rejected.
    let toml_128 = format!(
        "[package]\nname = \"ok\"\nversion = \"0.1.0\"\n[targets]\nsupported = {}{}\n",
        "[".repeat(128),
        "]".repeat(128)
    );
    assert!(
        parse_toml("emet.toml", &toml_128).is_ok(),
        "TOML nesting depth 128 must be accepted"
    );

    let toml_129 = format!(
        "[package]\nname = \"bad\"\nversion = \"0.1.0\"\n[targets]\nsupported = {}{}\n",
        "[".repeat(129),
        "]".repeat(129)
    );
    assert!(
        parse_toml("emet.toml", &toml_129).is_err(),
        "TOML nesting depth 129 must be rejected"
    );

    // Emet syntax boundary: depth 256 accepted, depth 257 rejected.
    let expr_256 = format!("x :: Int\nx = {}1{}\n", "(".repeat(256), ")".repeat(256));
    let mut bag_256 = DiagnosticBag::new();
    let parsed_256 = parse_module("ok_expr.emet", &expr_256, &mut bag_256);
    assert!(
        parsed_256.is_some() && !bag_256.has_errors(false),
        "Emet expression nesting depth 256 must be accepted: {:?}",
        bag_256.resolve()
    );

    let expr_257 = format!("x :: Int\nx = {}1{}\n", "(".repeat(257), ")".repeat(257));
    let mut bag_257 = DiagnosticBag::new();
    let _ = parse_module("bad_expr.emet", &expr_257, &mut bag_257);
    assert!(
        bag_257.has_errors(false),
        "Emet expression nesting depth 257 must be rejected"
    );

    let ty_256 = format!("x :: {}Int{}\nx = 1\n", "(".repeat(256), ")".repeat(256));
    let mut ty_bag_256 = DiagnosticBag::new();
    let parsed_ty_256 = parse_module("ok_ty.emet", &ty_256, &mut ty_bag_256);
    assert!(
        parsed_ty_256.is_some() && !ty_bag_256.has_errors(false),
        "Emet type nesting depth 256 must be accepted: {:?}",
        ty_bag_256.resolve()
    );

    let ty_257 = format!("x :: {}Int{}\nx = 1\n", "(".repeat(257), ")".repeat(257));
    let mut ty_bag_257 = DiagnosticBag::new();
    let _ = parse_module("bad_ty.emet", &ty_257, &mut ty_bag_257);
    assert!(
        ty_bag_257.has_errors(false),
        "Emet type nesting depth 257 must be rejected"
    );
}

#[test]
fn adr0009_a3_verifies_lean4_path_containment_model_without_sorry() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lean_path = manifest_dir.join("formal/PathContainment.lean");
    let doc_path = manifest_dir.join("docs/research/formal-verification-models.md");

    let lean_src = fs::read_to_string(&lean_path).expect("formal/PathContainment.lean must exist");
    assert!(
        !contains_identifier(&lean_src, "sorry"),
        "formal/PathContainment.lean must not contain sorry"
    );
    assert!(
        !contains_identifier(&lean_src, "admit"),
        "formal/PathContainment.lean must not contain admit"
    );
    assert!(lean_src.contains("theorem"));

    if let Ok(ver) = Command::new("lean").arg("--version").output()
        && ver.status.success()
    {
        let out = Command::new("lean")
            .arg(&lean_path)
            .output()
            .expect("run lean on formal/PathContainment.lean");
        assert!(
            out.status.success(),
            "lean formal/PathContainment.lean failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let doc_src = fs::read_to_string(&doc_path)
        .expect("docs/research/formal-verification-models.md must exist");
    assert!(doc_src.contains("formal/PathContainment.lean"));
    assert!(doc_src.contains("src/runtime/mod.rs"));
    assert!(doc_src.contains("src/manifest.rs"));
    assert!(doc_src.contains("src/syntax.rs"));
}
