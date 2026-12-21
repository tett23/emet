//! Emet ADR 0139: uses in doctest inputs count for `E07101` and `E07103`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::json::{JsonValue, parse_json};

fn temp_file(label: &str, source: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("emet-adr0139-{label}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("Sample.emet");
    fs::write(&path, source).expect("write sample");
    path
}

/// Runs `emet lint --format json` and returns `(code, line)` of every diagnostic.
fn lint(label: &str, source: &str) -> Vec<(String, u64)> {
    let path = temp_file(label, source);
    let output = Command::new(env!("CARGO_BIN_EXE_emet"))
        .args(["lint", "--format", "json"])
        .arg(&path)
        .output()
        .expect("run emet lint");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    let _ = fs::remove_dir_all(path.parent().unwrap());
    let mut found: Vec<(String, u64)> = stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let value = parse_json(line).unwrap_or_else(|e| panic!("{e:?}: {line}"));
            let code = value
                .get("code")
                .and_then(JsonValue::as_str)
                .expect("code")
                .to_owned();
            let line_no = value
                .get("span")
                .and_then(|s| s.get("line"))
                .and_then(JsonValue::as_u64)
                .or_else(|| value.get("line").and_then(JsonValue::as_u64))
                .unwrap_or(0);
            (code, line_no)
        })
        .collect();
    found.sort();
    found
}

fn codes(found: &[(String, u64)]) -> Vec<&str> {
    found.iter().map(|(c, _)| c.as_str()).collect()
}

const TRIM_DOC: &str = "import std::String::{trim}\n\n-- >>> trim \"  a  \"\n-- \"a\"\n";

/// ADR 0139 I1: ドキュメントテストだけで使う import に E07101 を出さない
#[test]
fn adr0139_i1_import_used_only_by_doctest() {
    assert_eq!(codes(&lint("i1", TRIM_DOC)), Vec::<&str>::new());
}

/// ADR 0139 A1: TrimDoc.emet に E07101 を出さない
#[test]
fn adr0139_a1_trim_doc() {
    let found = lint("a1", TRIM_DOC);
    assert!(!codes(&found).contains(&"E07101"), "{found:?}");
}

/// ADR 0139 I2: ドキュメントテストだけで使う非公開の宣言に E07103 を出さない
#[test]
fn adr0139_i2_private_decl_used_only_by_doctest() {
    let source = "helper :: Int -> Int\nhelper n = n + 1\n\n-- >>> helper 1\n-- 2\n";
    assert_eq!(codes(&lint("i2", source)), Vec::<&str>::new());
    let unused = "helper :: Int -> Int\nhelper n = n + 1\n\n-- >>> 1 + 1\n-- 2\n";
    assert_eq!(codes(&lint("i2-unused", unused)), vec!["E07103"]);
}

/// ADR 0139 I3: ドキュメントテストのないファイルの診断は変わらない
#[test]
fn adr0139_i3_no_doctest_unchanged() {
    let source = "import std::String::{trim}\n\nhelper :: Int -> Int\nhelper n = n + 1\n";
    assert_eq!(
        lint("i3", source),
        vec![("E07101".to_owned(), 1), ("E07103".to_owned(), 3)]
    );
}

/// ADR 0139 I4: 解析できない入力は参照も診断も足さない
#[test]
fn adr0139_i4_unparsable_input_adds_nothing() {
    let only_bad = "import std::String::{trim}\n\n-- >>> trim (\n-- \"a\"\n";
    assert_eq!(lint("i4", only_bad), vec![("E07101".to_owned(), 1)]);
    let mixed =
        "import std::String::{trim}\n\n-- >>> trim (\n-- \"a\"\n\n-- >>> trim \" a \"\n-- \"a\"\n";
    assert_eq!(codes(&lint("i4-mixed", mixed)), Vec::<&str>::new());
}

/// ADR 0139 I6: どこからも参照されない import には今と同じく E07101 を出す
#[test]
fn adr0139_i6_unreferenced_import_still_reported() {
    let source = "import std::String::{trim}\n\n-- >>> 1 + 1\n-- 2\n";
    assert_eq!(lint("i6", source), vec![("E07101".to_owned(), 1)]);
}
