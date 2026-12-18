use std::fs;
use std::path::Path;

use emet::lsp::{file_uri_to_path_str, path_to_file_uri_str};
use emet::manifest::EmetManifest;
use emet::module::resolve_project_with_provider;
use emet::vfs::{MemorySourceProvider, normalize_windows_path_str};

#[test]
fn adr0105_i1_import_and_manifest_enforce_forward_slash() {
    // 1. Valid `/` entry and relative `./sub/mod.emet` import succeed.
    let ok_manifest = "\
[package]
name = \"slash_pkg\"
version = \"0.1.0\"
edition = \"2024\"
entry = \"src/main.emet\"
";
    let parsed_ok =
        EmetManifest::parse("emet.toml", ok_manifest).expect("valid forward-slash emet.toml");
    assert_eq!(parsed_ok.package.entry.as_deref(), Some("src/main.emet"));

    let ok_provider = MemorySourceProvider::new()
        .with_file("emet.toml", ok_manifest)
        .with_file(
            "src/main.emet",
            "import \"./sub/mod.emet\"\npub main :: Int\nmain = 0\n",
        )
        .with_file("src/sub/mod.emet", "pub answer :: Int\nanswer = 42\n");
    let ok_res = resolve_project_with_provider(Path::new(""), &ok_provider);
    assert!(
        !ok_res.diagnostics.has_errors(false),
        "expected forward-slash relative import to succeed: {:?}",
        ok_res.diagnostics.resolve()
    );
    assert!(
        ok_res
            .topological_order
            .as_ref()
            .is_some_and(|v| v.len() >= 2),
        "expected forward-slash relative import to resolve target module, got {:?}",
        ok_res.topological_order
    );

    // 2. Backslash relative import `.\sub\mod.emet` must be rejected with a diagnostic error.
    let bad_import_provider = MemorySourceProvider::new()
        .with_file("emet.toml", ok_manifest)
        .with_file(
            "src/main.emet",
            "import \".\\\\sub\\\\mod.emet\"\npub main :: Int\nmain = 0\n",
        )
        .with_file("src/sub/mod.emet", "pub answer :: Int\nanswer = 42\n");
    let bad_import_res = resolve_project_with_provider(Path::new(""), &bad_import_provider);
    assert!(
        bad_import_res.diagnostics.has_errors(false),
        "backslash relative import must be rejected"
    );

    // 3. Backslash `entry = "src\main.emet"` in emet.toml must be rejected.
    let bad_entry_manifest = "\
[package]
name = \"slash_pkg\"
version = \"0.1.0\"
edition = \"2024\"
entry = \"src\\\\main.emet\"
";
    let bad_entry_err = EmetManifest::parse("emet.toml", bad_entry_manifest)
        .expect_err("backslash entry must be rejected");
    assert!(
        bad_entry_err.has_errors(false),
        "backslash entry diagnostic expected"
    );

    // 4. Backslash `path = "..\dep"` in emet.toml dependencies must be rejected.
    let bad_dep_manifest = "\
[package]
name = \"slash_pkg\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
dep = { path = \"..\\\\dep\" }
";
    let bad_dep_err = EmetManifest::parse("emet.toml", bad_dep_manifest)
        .expect_err("backslash dependency path must error");
    assert!(
        bad_dep_err.has_errors(false),
        "backslash dependency path diagnostic expected"
    );

    // Forward-slash `path = "../dep"` remains accepted.
    let ok_dep_manifest = "\
[package]
name = \"slash_pkg\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
dep = { path = \"../dep\" }
";
    let parsed_dep =
        EmetManifest::parse("emet.toml", ok_dep_manifest).expect("forward-slash dep path");
    assert_eq!(
        parsed_dep.dependencies["dep"].path.as_deref(),
        Some("../dep")
    );
}

#[test]
fn adr0105_i2_windows_verbatim_and_file_uri_normalization() {
    // Verbatim disk prefix `\\?\C:\...` -> `C:/...`
    let verbatim = r"\\?\C:\work\pkg\src\Main.emet";
    let normalized = normalize_windows_path_str(verbatim);
    assert_eq!(normalized, "C:/work/pkg/src/Main.emet");
    assert!(!normalized.contains('\\'));
    assert!(!normalized.starts_with("//?/"));

    // Verbatim UNC prefix `\\?\UNC\server\share\pkg\Main.emet` -> `//server/share/pkg/Main.emet`
    let unc_verbatim = r"\\?\UNC\server\share\pkg\Main.emet";
    assert_eq!(
        normalize_windows_path_str(unc_verbatim),
        "//server/share/pkg/Main.emet"
    );

    // Path -> LSP file:/// URI (strips verbatim prefix and converts `\` -> `/`)
    let uri = path_to_file_uri_str(verbatim);
    assert_eq!(uri, "file:///C:/work/pkg/src/Main.emet");

    // LSP file:/// URI -> normalized `/` path (no leading `/` before `C:`)
    let roundtrip = file_uri_to_path_str(&uri).expect("decode Windows file URI");
    assert_eq!(roundtrip, "C:/work/pkg/src/Main.emet");
    assert_eq!(path_to_file_uri_str(&roundtrip), uri);

    // Percent-encoded drive colon (`file:///c%3A/...`) from VS Code on Windows
    let encoded_uri = "file:///c%3A/work/pkg/src/Main.emet";
    assert_eq!(
        file_uri_to_path_str(encoded_uri).as_deref(),
        Some("C:/work/pkg/src/Main.emet")
    );

    // Unix file URI and mem URI remain intact.
    assert_eq!(
        path_to_file_uri_str("/work/pkg/src/Main.emet"),
        "file:///work/pkg/src/Main.emet"
    );
    assert_eq!(
        file_uri_to_path_str("file:///work/pkg/src/Main.emet").as_deref(),
        Some("/work/pkg/src/Main.emet")
    );
    assert_eq!(
        file_uri_to_path_str("mem:///src/Main.emet").as_deref(),
        Some("src/Main.emet")
    );
}

#[test]
fn adr0105_i3_a1_ci_and_docs_synced() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    assert!(
        ci_yml.contains("cargo test --locked --lib\n")
            || ci_yml.contains("cargo test --locked --lib "),
        "rust-windows must run full `cargo test --locked --lib`"
    );
    assert!(
        ci_yml.contains("--test adr0105"),
        "rust-windows must run `adr0105` integration tests"
    );

    let adr_doc =
        fs::read_to_string(root.join("docs/adr/0105-windows-native-and-slash-import-paths.md"))
            .expect("read ADR 0105");
    assert!(
        adr_doc.contains("\nStatus: accepted\n"),
        "ADR 0105 must be marked accepted"
    );

    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");
    assert!(
        specs.contains("0105-windows-native-and-slash-import-paths.md"),
        "docs/specifications.md must reference ADR 0105"
    );
}
