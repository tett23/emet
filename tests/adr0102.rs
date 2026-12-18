use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn adr0102_i1_count_script_reports_exact_ignore_count() {
    let root = repo_root();
    let script = root.join("scripts/ci/test-skip-count.sh");

    let temp = std::env::temp_dir().join(format!("emet-adr0102-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(temp.join("tests")).unwrap();

    // Empty tree -> 0
    let out_empty = Command::new("sh")
        .arg(&script)
        .arg(&temp)
        .output()
        .expect("run test-skip-count.sh on empty tree");
    assert!(out_empty.status.success());
    assert_eq!(String::from_utf8_lossy(&out_empty.stdout).trim(), "0");

    // Tree without ignore -> 0
    fs::write(temp.join("tests/clean.rs"), "#[test]\nfn ok() {}\n").unwrap();
    let out_clean = Command::new("sh")
        .arg(&script)
        .arg(&temp)
        .output()
        .expect("run test-skip-count.sh on clean tree");
    assert!(out_clean.status.success());
    assert_eq!(String::from_utf8_lossy(&out_clean.stdout).trim(), "0");

    // Tree with 3 ignore forms -> 3
    let sample = format!(
        "{}\nfn a() {{}}\n{}\nfn b() {{}}\n{}\nfn c() {{}}\n",
        concat!("#", "[ignore]"),
        concat!("  #", "[ignore = \"reason\"]"),
        concat!("#", "[cfg_attr(unix, ignore)]"),
    );
    fs::write(temp.join("tests/ignored.rs"), sample).unwrap();
    let out_three = Command::new("sh")
        .arg(&script)
        .arg(&temp)
        .output()
        .expect("run test-skip-count.sh on tree with 3 ignores");
    assert!(out_three.status.success());
    assert_eq!(String::from_utf8_lossy(&out_three.stdout).trim(), "3");

    let _ = fs::remove_dir_all(&temp);
}

#[test]
fn adr0102_a1_budgets_md_and_repo_skip_count_are_zero() {
    let root = repo_root();
    let budgets = fs::read_to_string(root.join("docs/budgets.md")).expect("read docs/budgets.md");
    assert!(
        budgets.contains("| `テストの skip 件数` | `件` | `<=` | `0` | `sh scripts/ci/test-skip-count.sh` | `ADR 0102 A1` |"),
        "docs/budgets.md must contain ADR 0102 skip=0 budget row"
    );

    let out = Command::new("sh")
        .arg(root.join("scripts/ci/test-skip-count.sh"))
        .arg(&root)
        .output()
        .expect("run test-skip-count.sh on repo");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "0",
        "repo must have 0 ignored/skipped Rust tests"
    );
}

#[test]
fn adr0102_a2_validate_budgets_checks_skip_count() {
    let root = repo_root();
    let validate = fs::read_to_string(Path::new(&root).join("scripts/ci/validate-budgets.sh"))
        .expect("read scripts/ci/validate-budgets.sh");
    assert!(
        validate.contains("sh scripts/ci/test-skip-count.sh"),
        "validate-budgets.sh must check scripts/ci/test-skip-count.sh"
    );
    assert!(
        validate.contains("$5 != \"0\"") || validate.contains("$8 + 0 != 0"),
        "validate-budgets.sh must enforce skip count == 0"
    );
}
