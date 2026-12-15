//! Emet ADR 0077: the row kind and row-parameterized types.
//!
//! I6, I7 and I12 are unit tests of `src/typesys.rs`, since they read the results of
//! unification. A4 (the specification and the READMEs) is checked by hand, and A5 (the LSP
//! budget) by `bin/budget-check`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use emet::diagnostic::DiagnosticBag;
use emet::syntax::parse_module;
use emet::typesys::{check_module_with_artifacts, format_scheme_for_hover};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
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
        let artifacts = check_module_with_artifacts(&rel, &src, &module, &mut bag);
        if bag.has_errors(false) {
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
