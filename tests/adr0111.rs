use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::diagnostic::Severity;
use emet::haskell_import::{collect_haskell_dep_sources, validate_haskell_safe_sugar_source};
use emet::manifest::EmetManifest;
use emet::typesys::check_project_dir;
use emet::vfs::OsSourceProvider;

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0111_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn write_project(dir: &Path, emet_toml: &str, main_emet: &str, extra_files: &[(&str, &str)]) {
    fs::create_dir_all(dir.join("src")).expect("create src/");
    fs::write(dir.join("emet.toml"), emet_toml).expect("write emet.toml");
    fs::write(dir.join("src/main.emet"), main_emet).expect("write src/main.emet");
    for (rel, body) in extra_files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, body).expect("write extra file");
    }
}

#[test]
fn adr0111_i1_accept_safe_sugar_extensions() {
    let dir = unique_temp_dir("i1_accept");
    let hs_src = r#"{-# LANGUAGE OverloadedStrings, LambdaCase, BangPatterns, ScopedTypeVariables, MultiWayIf #-}
module SugarMod (classify) where

classify :: Int -> Int
classify !n = if
  | n > 0     -> 1
  | n < 0     -> -1
  | otherwise -> 0
"#;
    assert!(
        validate_haskell_safe_sugar_source(hs_src, "SugarMod.hs").is_ok(),
        "safe sugar extensions should pass policy validation"
    );

    let extra_safe = r#"{-# LANGUAGE TupleSections, PatternSynonyms, ViewPatterns, NoImplicitPrelude, Haskell2010 #-}
module ExtraSafe where
x :: Int
x = 1
"#;
    assert!(
        validate_haskell_safe_sugar_source(extra_safe, "ExtraSafe.hs").is_ok(),
        "additional safe sugar extensions and harmless negative/edition pragmas should pass"
    );

    write_project(
        &dir,
        r#"
[package]
name = "app"
version = "0.1.0"

[dependencies]
sugar = { path = "hs", lang = "haskell" }
"#,
        r#"
import sugar::{classify}

pub main :: Int
main = classify 42
"#,
        &[("hs/SugarMod.hs", hs_src)],
    );

    let res = check_project_dir(&dir);
    assert!(
        !res.has_errors(false),
        "expected safe sugar project check to succeed, got: {:#?}",
        res.resolve()
    );
}

#[test]
fn adr0111_i1_reject_unsafe_or_type_system_extensions() {
    let cases = [
        (
            "TypeFamilies",
            "{-# LANGUAGE TypeFamilies #-}\nmodule M where\nx = 1\n",
        ),
        (
            "RankNTypes",
            "{-# LANGUAGE RankNTypes #-}\nmodule M where\nx = 1\n",
        ),
        ("CPP", "{-# LANGUAGE CPP #-}\nmodule M where\nx = 1\n"),
        (
            "MagicHash",
            "{-# LANGUAGE MagicHash #-}\nmodule M where\nx = 1\n",
        ),
        (
            "ForeignFunctionInterface",
            "{-# LANGUAGE ForeignFunctionInterface #-}\nmodule M where\nx = 1\n",
        ),
        (
            "foreign import",
            "module M where\nforeign import ccall \"c_fn\" cFn :: Int -> Int\n",
        ),
        (
            "foreign export",
            "module M where\nforeign export ccall \"hs_fn\" hsFn :: Int -> Int\nhsFn x = x\n",
        ),
    ];

    for (label, src) in cases {
        let err = validate_haskell_safe_sugar_source(src, "M.hs")
            .expect_err(&format!("{label} must be rejected"));
        let bag = emet::diagnostic::DiagnosticBag::new().with(*err);
        assert!(
            bag.resolve().iter().any(|d| d.code().as_str() == "E03006"),
            "{label} should report E03006, got: {:#?}",
            bag.resolve()
        );
    }

    let dir = unique_temp_dir("i1_reject");
    write_project(
        &dir,
        r#"
[package]
name = "app"
version = "0.1.0"

[dependencies]
bad = { path = "hs", lang = "haskell" }
"#,
        r#"
import bad::{x}

pub main :: Int
main = x
"#,
        &[(
            "hs/BadMod.hs",
            "{-# LANGUAGE TypeFamilies #-}\nmodule BadMod (x) where\nx :: Int\nx = 1\n",
        )],
    );
    let res = check_project_dir(&dir);
    assert!(
        res.resolve().iter().any(|d| d.code().as_str() == "E03006"),
        "expected E03006 for TypeFamilies in project check, got: {:#?}",
        res.resolve()
    );
}

#[test]
fn adr0111_i2_apply_cabal_default_extensions() {
    let dir = unique_temp_dir("i2_apply");
    let cabal = r#"
cabal-version: 3.0
name: my-hs-pkg
version: 0.1.0

library
  hs-source-dirs: src
  default-language: GHC2021
  default-extensions:
    LambdaCase
    OverloadedStrings
"#;
    // No {-# LANGUAGE ... #-} pragma in .hs source; relies on .cabal default-extensions.
    let hs_src = r#"module CabalSugar (incIfPos) where

incIfPos :: Int -> Int
incIfPos x = case x > 0 of
  True -> x + 1
  False -> 0
"#;
    write_project(
        &dir,
        r#"
[package]
name = "app"
version = "0.1.0"

[dependencies]
pkg = { path = "pkg/src", lang = "haskell" }
"#,
        r#"
import pkg::{incIfPos}

pub main :: Int
main = incIfPos 10
"#,
        &[
            ("pkg/my-hs-pkg.cabal", cabal),
            ("pkg/src/CabalSugar.hs", hs_src),
        ],
    );

    let provider = OsSourceProvider::new();
    let collected =
        collect_haskell_dep_sources(&dir, "pkg", "pkg/src", &provider, &BTreeMap::new())
            .expect("collect should succeed");
    assert!(
        collected
            .default_extensions
            .contains(&"LambdaCase".to_owned()),
        "expected LambdaCase in default_extensions, got {:?}",
        collected.default_extensions
    );
    assert!(
        collected
            .default_extensions
            .contains(&"OverloadedStrings".to_owned()),
        "expected OverloadedStrings in default_extensions, got {:?}",
        collected.default_extensions
    );
    // GHC2021 implicitly enables safe sugar BangPatterns and TupleSections, not unsafe ones.
    assert!(
        collected
            .default_extensions
            .contains(&"BangPatterns".to_owned()),
        "expected GHC2021 safe sugar BangPatterns in default_extensions, got {:?}",
        collected.default_extensions
    );
    assert!(
        !collected
            .default_extensions
            .contains(&"RankNTypes".to_owned()),
        "unsafe GHC2021 extensions must not be enabled: {:?}",
        collected.default_extensions
    );

    let res = check_project_dir(&dir);
    assert!(
        !res.has_errors(false),
        "expected project with .cabal default-extensions to pass check, got: {:#?}",
        res.resolve()
    );
}

#[test]
fn adr0111_i2_reject_disallowed_cabal_default_extensions() {
    let dir = unique_temp_dir("i2_reject");
    let cabal = r#"
cabal-version: 3.0
name: bad-pkg
version: 0.1.0

library
  hs-source-dirs: src
  default-extensions: StaticPointers
"#;
    let hs_src = r#"module PureMod (val) where
val :: Int
val = 7
"#;
    write_project(
        &dir,
        r#"
[package]
name = "app"
version = "0.1.0"

[dependencies]
bad = { path = "pkg/src", lang = "haskell" }
"#,
        r#"
import bad::{val}

pub main :: Int
main = val
"#,
        &[("pkg/bad.cabal", cabal), ("pkg/src/PureMod.hs", hs_src)],
    );

    let provider = OsSourceProvider::new();
    let err = collect_haskell_dep_sources(&dir, "bad", "pkg/src", &provider, &BTreeMap::new())
        .expect_err("StaticPointers in .cabal default-extensions must fail");
    assert!(
        err.resolve().iter().any(|d| d.code().as_str() == "E03006"),
        "expected E03006 for disallowed .cabal extension, got: {:#?}",
        err.resolve()
    );
}

#[test]
fn adr0111_i2_missing_cabal_defaults_to_empty() {
    let dir = unique_temp_dir("i2_missing_cabal");
    let hs_src = r#"module NoCabal (addOne) where
addOne :: Int -> Int
addOne x = x + 1
"#;
    write_project(
        &dir,
        r#"
[package]
name = "app"
version = "0.1.0"

[dependencies]
plain = { path = "hs", lang = "haskell" }
"#,
        r#"
import plain::{addOne}

pub main :: Int
main = addOne 1
"#,
        &[("hs/NoCabal.hs", hs_src)],
    );

    let provider = OsSourceProvider::new();
    let collected = collect_haskell_dep_sources(&dir, "plain", "hs", &provider, &BTreeMap::new())
        .expect("missing .cabal should still succeed");
    assert!(
        collected.default_extensions.is_empty(),
        "expected empty default_extensions when .cabal is absent, got {:?}",
        collected.default_extensions
    );
}

#[test]
fn adr0111_i3_resolve_parent_relative_haskell_dep_path() {
    let base = unique_temp_dir("i3_parent_rel");
    let app_dir = base.join("app");
    let ext_dir = base.join("ext_hs");
    fs::create_dir_all(ext_dir.join("src")).expect("create ext_hs/src");
    fs::write(
        ext_dir.join("ext-hs.cabal"),
        "cabal-version: 3.0\nname: ext-hs\nversion: 0.1.0\nlibrary\n  default-extensions: LambdaCase\n",
    )
    .expect("write .cabal");
    fs::write(
        ext_dir.join("src/ExtMod.hs"),
        "module ExtMod (dbl) where\ndbl :: Int -> Int\ndbl x = x + x\n",
    )
    .expect("write ExtMod.hs");

    write_project(
        &app_dir,
        r#"
[package]
name = "app"
version = "0.1.0"

[dependencies]
ext = { path = "../ext_hs/src", lang = "haskell" }
"#,
        r#"
import ext::{dbl}

pub main :: Int
main = dbl 21
"#,
        &[],
    );

    let provider = OsSourceProvider::new();
    let collected = collect_haskell_dep_sources(
        &app_dir,
        "ext",
        "../ext_hs/src",
        &provider,
        &BTreeMap::new(),
    )
    .expect("parent-relative Haskell dep path should resolve");
    assert_eq!(collected.files.len(), 1);
    assert_eq!(collected.default_extensions, vec!["LambdaCase".to_owned()]);

    let res = check_project_dir(&app_dir);
    assert!(
        !res.has_errors(false),
        "expected check_project_dir with ../ext_hs/src to succeed, got: {:#?}",
        res.resolve()
    );
}

#[test]
fn adr0111_i3_reject_invalid_haskell_dep_paths_without_duplicate_errors() {
    let invalid_paths = ["/abs/path/src", r"foo\bar\src", ""];
    for bad_path in invalid_paths {
        let toml = format!(
            r#"
[package]
name = "app"
version = "0.1.0"

[dependencies]
bad = {{ path = "{bad_path}", lang = "haskell" }}
"#,
        );
        let escaped_toml = if bad_path.contains('\\') {
            toml.replace(bad_path, r"foo\\bar\\src")
        } else {
            toml
        };
        let err_bag = EmetManifest::parse("emet.toml", &escaped_toml)
            .expect_err(&format!("path `{bad_path}` must fail manifest validation"));
        let resolved = err_bag.resolve();
        let errors: Vec<_> = resolved
            .iter()
            .filter(|d| d.severity() == Severity::Error)
            .collect();
        assert_eq!(
            errors.len(),
            1,
            "expected exactly 1 error without duplicates for `{bad_path}`, got: {:#?}",
            errors
        );
    }
}
