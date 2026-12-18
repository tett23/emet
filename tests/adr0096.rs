//! Emet ADR 0096: sync peg-hs to `5d4e8fc` and generate highlight definitions.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use emet::peg_json::resolve_peg_hs_bin;

const EXPECTED_PEG_HS_REV: &str = "3ec8b813e6fa09bebc828864abd2239418058e99";
const EXPECTED_PEG_HS_SHORT: &str = "3ec8b81";
const OLD_PEG_HS_SHORT: &str = "5c9e704";

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "emet-adr0096-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn collect_relative_files(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    let entries =
        fs::read_dir(dir).unwrap_or_else(|err| panic!("read dir {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_relative_files(base, &path, out);
        } else {
            let rel = path.strip_prefix(base).expect("strip prefix").to_path_buf();
            let bytes =
                fs::read(&path).unwrap_or_else(|err| panic!("read file {}: {err}", path.display()));
            out.insert(rel, bytes);
        }
    }
}

fn peg_hs_bin() -> PathBuf {
    resolve_peg_hs_bin(None)
        .unwrap_or_else(|err| panic!("peg-hs binary must be available via PEG_HS or PATH: {err:?}"))
}

#[test]
fn adr0096_i1_setup_script_and_docs_pin_5d4e8fc() {
    let setup_script =
        fs::read_to_string(repo_root().join("scripts/setup-peg-hs.sh")).expect("read setup script");
    assert!(
        setup_script.contains(&format!("peg_hs_rev={EXPECTED_PEG_HS_REV}")),
        "scripts/setup-peg-hs.sh must pin peg_hs_rev={EXPECTED_PEG_HS_REV}"
    );

    for rel in ["docs/specifications.md", "README.md", "README.ja.md"] {
        let content = fs::read_to_string(repo_root().join(rel))
            .unwrap_or_else(|err| panic!("read {rel}: {err}"));
        assert!(
            content.contains(EXPECTED_PEG_HS_REV),
            "{rel} must reference {EXPECTED_PEG_HS_REV}"
        );
        assert!(
            !content.contains(OLD_PEG_HS_SHORT),
            "{rel} must not still reference {OLD_PEG_HS_SHORT}"
        );
    }

    for rel in ["README.md", "README.ja.md"] {
        let content = fs::read_to_string(repo_root().join(rel))
            .unwrap_or_else(|err| panic!("read {rel}: {err}"));
        assert!(
            content.contains(EXPECTED_PEG_HS_SHORT),
            "{rel} must reference short hash {EXPECTED_PEG_HS_SHORT}"
        );
    }
}

#[test]
fn adr0096_i2_generated_highlight_definitions_match_peg_hs() {
    let peg_hs = peg_hs_bin();
    let grammar_path = repo_root().join("grammar/Emet.hpeg");
    let temp = TempDir::new("highlight-defs");

    let generated_tm = temp.0.join("emet.tmLanguage.json");
    let tm_out = Command::new(&peg_hs)
        .args(["highlight", "--format", "textmate", "--name", "emet", "-o"])
        .arg(&generated_tm)
        .arg(&grammar_path)
        .output()
        .expect("run peg-hs highlight textmate");
    assert!(
        tm_out.status.success(),
        "peg-hs highlight textmate failed: {}",
        String::from_utf8_lossy(&tm_out.stderr)
    );
    assert!(
        tm_out.stderr.is_empty(),
        "peg-hs highlight textmate produced stderr warnings/errors: {}",
        String::from_utf8_lossy(&tm_out.stderr)
    );

    let committed_tm_path = repo_root().join("editors/textmate/emet.tmLanguage.json");
    let committed_tm = fs::read(&committed_tm_path)
        .unwrap_or_else(|err| panic!("read {}: {err}", committed_tm_path.display()));
    let actual_tm = fs::read(&generated_tm).expect("read generated tmLanguage");
    assert_eq!(
        committed_tm, actual_tm,
        "editors/textmate/emet.tmLanguage.json is out of sync with peg-hs highlight"
    );

    let generated_ts_dir = temp.0.join("tree-sitter-emet");
    let ts_out = Command::new(&peg_hs)
        .args([
            "highlight",
            "--format",
            "tree-sitter",
            "--name",
            "emet",
            "-o",
        ])
        .arg(&generated_ts_dir)
        .arg(&grammar_path)
        .output()
        .expect("run peg-hs highlight tree-sitter");
    assert!(
        ts_out.status.success(),
        "peg-hs highlight tree-sitter failed: {}",
        String::from_utf8_lossy(&ts_out.stderr)
    );
    assert!(
        ts_out.stderr.is_empty(),
        "peg-hs highlight tree-sitter produced stderr warnings/errors: {}",
        String::from_utf8_lossy(&ts_out.stderr)
    );

    let committed_ts_dir = repo_root().join("editors/tree-sitter-emet");
    assert!(
        committed_ts_dir.is_dir(),
        "missing directory {}",
        committed_ts_dir.display()
    );

    let mut expected_files = BTreeMap::new();
    collect_relative_files(&generated_ts_dir, &generated_ts_dir, &mut expected_files);
    for required in [
        "grammar.js",
        "src/scanner.c",
        "queries/highlights.scm",
        "queries/injections.scm",
        "tree-sitter.json",
    ] {
        assert!(
            expected_files.contains_key(Path::new(required)),
            "expected generated tree-sitter file {required}"
        );
    }

    let mut committed_files = BTreeMap::new();
    collect_relative_files(&committed_ts_dir, &committed_ts_dir, &mut committed_files);
    let expected_keys: Vec<_> = expected_files.keys().cloned().collect();
    let committed_keys: Vec<_> = committed_files.keys().cloned().collect();
    assert_eq!(
        committed_keys, expected_keys,
        "editors/tree-sitter-emet file set differs from peg-hs highlight output"
    );
    for (rel, expected_bytes) in &expected_files {
        assert_eq!(
            committed_files.get(rel),
            Some(expected_bytes),
            "editors/tree-sitter-emet/{} is out of sync with peg-hs highlight",
            rel.display()
        );
    }
}

#[test]
fn adr0096_i3_highlight_ranges_cover_emet_tokens() {
    let peg_hs = peg_hs_bin();
    let grammar_path = repo_root().join("grammar/Emet.hpeg");

    let stdlib_input = repo_root().join("stdlib/Function.emet");
    let stdlib_bytes = fs::read(&stdlib_input).expect("read stdlib/Function.emet");
    let stdlib_out = Command::new(&peg_hs)
        .args(["highlight", "--format", "ranges", "--input"])
        .arg(&stdlib_input)
        .arg(&grammar_path)
        .output()
        .expect("run peg-hs highlight ranges on stdlib/Function.emet");
    assert!(
        stdlib_out.status.success(),
        "peg-hs highlight ranges failed: {}",
        String::from_utf8_lossy(&stdlib_out.stderr)
    );
    let stdlib_stdout = String::from_utf8(stdlib_out.stdout).expect("utf8 stdout");
    let stdlib_lines: Vec<&str> = stdlib_stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .collect();
    assert!(
        !stdlib_lines.is_empty(),
        "expected non-empty ranges for stdlib/Function.emet"
    );
    for line in &stdlib_lines {
        let parts: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(parts.len(), 3, "invalid range line: {line}");
        let start: usize = parts[0].parse().expect("start offset");
        let end: usize = parts[1].parse().expect("end offset");
        assert!(
            start < end && end <= stdlib_bytes.len(),
            "invalid bounds: {line}"
        );
    }

    let temp = TempDir::new("highlight-ranges");
    let sample_path = temp.0.join("Sample.emet");
    let sample_src = "\
-- comment line
pub data Box a = Box a
f :: Int -> Int
f x = case x of
  0 -> let_ok
  _ -> 42
  where
    let_ok = 1
s :: String
s = \"hello\"
c :: Char
c = 'a'
sym :: Symbol
sym = :ok
";
    fs::write(&sample_path, sample_src).expect("write sample.emet");
    let sample_out = Command::new(&peg_hs)
        .args(["highlight", "--format", "ranges", "--input"])
        .arg(&sample_path)
        .arg(&grammar_path)
        .output()
        .expect("run peg-hs highlight ranges on sample");
    assert!(
        sample_out.status.success(),
        "peg-hs highlight ranges failed: {}",
        String::from_utf8_lossy(&sample_out.stderr)
    );
    let sample_stdout = String::from_utf8(sample_out.stdout).expect("utf8 stdout");
    let mut categories: Vec<(&str, &str)> = Vec::new();
    for line in sample_stdout.lines().filter(|l| !l.trim().is_empty()) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(parts.len(), 3, "invalid range line: {line}");
        let start: usize = parts[0].parse().expect("start offset");
        let end: usize = parts[1].parse().expect("end offset");
        assert!(
            start < end && end <= sample_src.len(),
            "invalid bounds: {line}"
        );
        categories.push((&sample_src[start..end], parts[2]));
    }

    for expected_cat in [
        "comment",
        "string",
        "number",
        "keyword",
        "constant",
        "type",
        "operator",
        "punctuation",
    ] {
        assert!(
            categories.iter().any(|(_, cat)| *cat == expected_cat),
            "expected highlight category {expected_cat} in ranges: {categories:?}"
        );
    }
    assert!(
        categories.contains(&("-- comment line", "comment")),
        "missing comment range: {categories:?}"
    );
    assert!(
        categories.contains(&("\"hello\"", "string")),
        "missing string range: {categories:?}"
    );
    assert!(
        categories.contains(&("'a'", "string")),
        "missing char literal range: {categories:?}"
    );
    assert!(
        categories.contains(&("42", "number")),
        "missing number range: {categories:?}"
    );
    assert!(
        categories.contains(&(":ok", "constant")),
        "missing symbol range: {categories:?}"
    );
    assert!(
        categories.contains(&("Int", "type")),
        "missing type range: {categories:?}"
    );
    assert!(
        categories.contains(&("pub", "keyword")),
        "missing keyword range: {categories:?}"
    );
}
