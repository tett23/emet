//! Emet ADR 0140: the examples of Emet ADR 0046 pass `emet fmt --check`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/tests")
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "emet_adr0140_{label}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn fmt_check(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_emet"))
        .args(["fmt", "--check"])
        .arg(path)
        .output()
        .expect("run emet fmt --check")
}

fn describe(output: &Output) -> String {
    format!(
        "status: {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// ADR 0140 I4, A1: the examples are formatted.
#[test]
fn adr0140_i4_a1_examples_are_formatted() {
    let output = fmt_check(&examples());
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

/// ADR 0140 A2: an example with spaces inside the import braces fails the check.
#[test]
fn adr0140_a2_unformatted_example_fails() {
    let dir = unique_temp_dir("a2");
    for entry in fs::read_dir(examples()).expect("read examples") {
        let path = entry.expect("example entry").path();
        if path.extension().is_some_and(|ext| ext == "emet") {
            fs::copy(&path, dir.join(path.file_name().unwrap())).expect("copy example");
        }
    }
    let append = dir.join("Append.emet");
    let source = fs::read_to_string(&append).expect("read Append.emet");
    let lines: Vec<&str> = source.lines().collect();
    assert_eq!(lines[4], "import std::String::{append}");
    let broken: String = lines
        .iter()
        .enumerate()
        .map(|(i, line)| {
            if i == 4 {
                "import std::String::{ append }\n".to_owned()
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    fs::write(&append, broken).expect("write broken copy");

    let output = fmt_check(&append);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let _ = fs::remove_dir_all(&dir);
}
