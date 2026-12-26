#![cfg(feature = "haskell-import")]
//! The `Paths_` module of a Haskell dependency has the version of its `.cabal` file
//! (Emet ADR 0167).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use std::collections::BTreeMap;

use emet::haskell_import::collect_haskell_dep_sources;
use emet::vfs::OsSourceProvider;
use haskell_project::Project;

const VERSION_HS: &str = "module Version (text) where
import Data.Version (showVersion)
import Paths_my_pkg (version)

text :: String
text = showVersion version
";

const PLAIN_HS: &str = "module Plain (one) where
one :: Int
one = 1
";

const PRINT_VERSION: &str = "import std::Haskell
import h::{text}

pub main :: String
main = Haskell.toString text
";

const PRINT_ONE: &str = "import std::Haskell
import h::{one}

pub main :: Int
main = Haskell.toInt one
";

fn version_project(cabal: &str) -> Project {
    Project::new(
        &[("Version.hs", VERSION_HS), ("my-pkg.cabal", cabal)],
        PRINT_VERSION,
    )
}

fn assert_version(cabal: &str, version: &str) {
    version_project(cabal).assert_runs(cabal, version);
}

/// Checks that the project has one error, an `E03006` with all of `has` in its message and
/// its help.
fn assert_error(label: &str, project: &Project, has: &[&str]) {
    let diags = project.diagnostics();
    let [diag] = diags.as_slice() else {
        panic!("{label}: {diags:#?}");
    };
    assert_eq!(diag.code().as_str(), "E03006", "{label}: {diag:#?}");
    let text = format!("{}\n{}", diag.message(), diag.help().unwrap_or_default());
    for part in has {
        assert!(text.contains(part), "{label}: `{part}` not in {text}");
    }
    assert!(!text.contains("--package"), "{label}: {text}");
}

#[test]
fn adr0167_i1_paths_module_has_the_cabal_version() {
    assert_version("name: my-pkg\nversion: 0.1.0.0\n", "0.1.0.0");
    assert_version("Name:   my-pkg\nversion:\n    0.1.0.0\n", "0.1.0.0");
}

#[test]
fn adr0167_i1_reads_top_level_fields_only() {
    assert_version(
        "cabal-version: 2.4
name: my-pkg
version: 1.2
version: 1.3 -- old

library
  version: 9
  default-language: Haskell2010
",
        "1.3",
    );
}

#[test]
fn adr0167_i1_reads_the_overlay() {
    let project = version_project("name: my-pkg\nversion: 1.2\n");
    let cabal = emet::vfs::canonicalize_normalized(&project.root().join("hs/my-pkg.cabal"))
        .expect("the .cabal file");
    let version = |overlay: &BTreeMap<_, _>| {
        let sources = collect_haskell_dep_sources(
            project.root(),
            "h",
            "hs",
            &OsSourceProvider::new(),
            overlay,
        )
        .unwrap_or_else(|e| panic!("{:#?}", e.resolve()));
        sources.package.expect("a package").version
    };
    assert_eq!(version(&BTreeMap::new()), [1, 2]);
    let unsaved = "name: my-pkg\nversion: 1.4\n".to_owned();
    assert_eq!(version(&BTreeMap::from([(cabal, unsaved)])), [1, 4]);
}

const TWO_DEPENDENCIES: &str = r#"
[package]
name = "hsproject"
version = "0.1.0"

[dependencies]
h = { path = "pkg/src", lang = "haskell" }
i = { path = "pkg/internal", lang = "haskell" }
"#;

#[test]
fn adr0167_i2_same_package_twice() {
    Project::new(&[], PRINT_VERSION)
        .with_files(&[
            ("emet.toml", TWO_DEPENDENCIES),
            ("pkg/my-pkg.cabal", "name: my-pkg\nversion: 2.0\n"),
            ("pkg/src/Version.hs", VERSION_HS),
            ("pkg/internal/Plain.hs", PLAIN_HS),
        ])
        .assert_runs("two directories of one package", "2.0");
}

#[test]
fn adr0167_i3_without_cabal_file() {
    Project::new(&[("Plain.hs", PLAIN_HS)], PRINT_ONE).assert_runs("no .cabal file", "1");

    let missing = "module Plain (one) where
import Paths_x (version)
one :: Int
one = version `seq` 1
";
    // With other modules, the error is at the one that imports the missing module.
    let other = "module Other (two) where\ntwo :: Int\ntwo = 2\n";
    for files in [
        &[("Plain.hs", missing)][..],
        &[("Other.hs", other), ("Plain.hs", missing)],
    ] {
        let project = Project::new(files, PRINT_ONE);
        assert_error(
            "a missing module",
            &project,
            &[
                "unknown module 'Paths_x'",
                "no Haskell dependency has a `.cabal` file that names this package",
            ],
        );
        assert_eq!(project.diagnostics()[0].span().file, "hs/Plain.hs");
    }
}

#[test]
fn adr0167_i3_name_mimoid_does_not_accept() {
    for cabal in [
        "name: \u{e9}\nversion: 1\n",
        "name: \u{e9}\nversion: abc\n",
        "name: my-pkg\n",
        "version: 1\n",
    ] {
        Project::new(&[("Plain.hs", PLAIN_HS), ("p.cabal", cabal)], PRINT_ONE)
            .assert_runs(cabal, "1");
    }
}

#[test]
fn adr0167_i4_bad_and_conflicting_versions() {
    for version in ["abc", "01", "1234567890"] {
        assert_error(
            version,
            &version_project(&format!("name: my-pkg\nversion: {version}\n")),
            &[&format!("`{version}`"), "hs/my-pkg.cabal"],
        );
    }
    let project = version_project("name: my-pkg\nversion: 1.0\n").with_dependency(
        "i",
        &[
            ("Plain.hs", PLAIN_HS),
            ("my-pkg.cabal", "name: my-pkg\nversion: 1.1\n"),
        ],
    );
    assert_error(
        "two versions",
        &project,
        &[
            "`my-pkg`",
            "1.0",
            "hs/my-pkg.cabal`",
            "1.1",
            "i/my-pkg.cabal`",
        ],
    );
}
