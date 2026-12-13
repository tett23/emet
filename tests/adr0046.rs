use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use emet::json::parse_json;

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/tests")
}

fn run_example(path: &Path, jobs: &str) -> (i32, Vec<(String, String)>) {
    let output = Command::new(env!("CARGO_BIN_EXE_emet"))
        .current_dir(path.parent().unwrap())
        .args([
            "test",
            path.file_name().unwrap().to_str().unwrap(),
            "--seed",
            "7",
            "--no-history",
            "--format",
            "json",
            "--jobs",
            jobs,
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let report = parse_json(&stdout).unwrap_or_else(|error| {
        panic!(
            "{}: {error:?}\nstdout: {stdout}\nstderr: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(report.get("seed").unwrap().as_u64(), Some(7));
    assert_eq!(report.get("jobs").unwrap().as_u64(), jobs.parse().ok());
    let results = report
        .get("results")
        .and_then(|value| value.as_array())
        .unwrap()
        .iter()
        .map(|result| {
            let field = |key| result.get(key).unwrap().as_str().unwrap().to_owned();
            (field("test_id"), field("outcome"))
        })
        .collect();
    (output.status.code().unwrap(), results)
}

fn matches_inventory(expected: &BTreeSet<&str>, results: &[(String, String)]) -> bool {
    let ids: BTreeSet<_> = results.iter().map(|(id, _)| id.as_str()).collect();
    !expected.is_empty()
        && ids == *expected
        && ids.len() == results.len()
        && results.iter().all(|(_, outcome)| outcome == "pass")
}

fn inventory(dir: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let raw = fs::read_to_string(dir.join("inventory.tsv")).expect("read example inventory");
    let mut entries = BTreeMap::<String, BTreeSet<String>>::new();
    for line in raw.lines() {
        let (file, id) = line
            .split_once('\t')
            .expect("filename and ID separated by a tab");
        assert!(!file.is_empty() && !id.is_empty());
        assert!(
            entries.entry(file.into()).or_default().insert(id.into()),
            "{line}"
        );
    }
    entries
}

#[test]
fn adr0046_i1_inventory() {
    let dir = examples();
    let expected = inventory(&dir);
    let sources: BTreeSet<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "emet"))
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert!(!sources.is_empty());
    assert_eq!(sources, expected.keys().cloned().collect());
    for (file, ids) in expected {
        let ids = ids.iter().map(String::as_str).collect();
        for jobs in ["1", "4"] {
            let (code, results) = run_example(&dir.join(&file), jobs);
            assert_eq!(code, 0, "{file}: {results:?}");
            assert!(matches_inventory(&ids, &results), "{file}: {results:?}");
            let mut missing = results.clone();
            missing.pop().unwrap();
            assert!(!matches_inventory(&ids, &missing));
            let mut duplicate = results.clone();
            duplicate.push(results[0].clone());
            assert!(!matches_inventory(&ids, &duplicate));
            let mut extra = results.clone();
            extra.push(("unexpected/id".into(), "pass".into()));
            assert!(!matches_inventory(&ids, &extra));
            for outcome in ["skipped", "fail", "timeout"] {
                let mut nonpassing = results.clone();
                nonpassing[0].1 = outcome.into();
                assert!(!matches_inventory(&ids, &nonpassing));
            }
        }
    }
}

struct ExampleCopy(PathBuf);

impl ExampleCopy {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("emet-adr0046-{}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn copy(&self, file: &str) -> PathBuf {
        let target = self.0.join(file);
        fs::copy(examples().join(file), &target).unwrap();
        target
    }
}

impl Drop for ExampleCopy {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn adr0046_i2_copy() {
    let original = examples().join("Double.emet");
    let original_bytes = fs::read(&original).unwrap();
    let dir = ExampleCopy::new("copy");
    let copy = dir.copy("Double.emet");
    let source = fs::read_to_string(&copy).unwrap();
    let failing = source.replace("4 (double 2)", "5 (double 2)");
    assert_ne!(failing, source);
    fs::write(&copy, failing).unwrap();
    let (code, results) = run_example(&copy, "4");
    assert_eq!(code, 1);
    assert_eq!(
        results,
        [
            ("double/zero".into(), "pass".into()),
            ("double/pair".into(), "fail".into()),
        ]
    );
    assert_eq!(fs::read(original).unwrap(), original_bytes);
}

#[test]
fn adr0046_a1_restore() {
    let dir = ExampleCopy::new("restore");
    for (file, before, after) in [
        ("Double.emet", "4 (double 2)", "5 (double 2)"),
        (
            "Reverse.emet",
            "(reverse (reverse items)) items",
            "(reverse (reverse items)) []",
        ),
        ("Append.emet", "-- \"hello\"", "-- \"goodbye\""),
    ] {
        let copy = dir.copy(file);
        let source = fs::read_to_string(&copy).unwrap();
        let (code, baseline) = run_example(&copy, "4");
        assert_eq!(code, 0, "{file}: {baseline:?}");
        assert!(!baseline.is_empty());
        assert!(baseline.iter().all(|(_, outcome)| outcome == "pass"));
        let failing = source.replacen(before, after, 1);
        assert_ne!(failing, source, "{file}");
        fs::write(&copy, failing).unwrap();
        let (code, results) = run_example(&copy, "4");
        assert_eq!(code, 1, "{file}: {results:?}");
        assert_eq!(
            results
                .iter()
                .filter(|(_, outcome)| outcome == "fail")
                .count(),
            1,
            "{file}"
        );
        fs::write(&copy, source).unwrap();
        assert_eq!(run_example(&copy, "4"), (0, baseline), "{file}");
    }
}
