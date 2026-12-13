use std::collections::BTreeSet;

const CI: &str = include_str!("../.github/workflows/ci.yml");
const FUZZ_MANIFEST: &str = include_str!("../fuzz/Cargo.toml");

fn fuzz_job() -> &'static str {
    let (_, jobs) = CI.split_once("\n  fuzz:\n").expect("fuzz job exists");
    let end = jobs
        .match_indices("\n  ")
        .find_map(|(index, _)| (!jobs[index + 3..].starts_with(' ')).then_some(index))
        .unwrap_or(jobs.len());
    &jobs[..end]
}

fn targets() -> BTreeSet<&'static str> {
    FUZZ_MANIFEST
        .lines()
        .filter_map(|line| line.strip_prefix("name = \""))
        .filter_map(|name| name.strip_suffix('"'))
        .filter(|name| *name != "emet-fuzz")
        .collect()
}

#[test]
fn adr0055_i1_target_partition_and_options() {
    let workflow = fuzz_job();
    let (matrix, steps) = workflow
        .split_once("\n    steps:\n")
        .expect("fuzz job has a matrix and steps");
    let assigned: Vec<_> = matrix
        .lines()
        .filter_map(|line| {
            line.strip_prefix("          - first: ")
                .or_else(|| line.strip_prefix("            second: "))
        })
        .collect();
    assert_eq!(assigned.len(), 12);
    assert_eq!(assigned.into_iter().collect::<BTreeSet<_>>(), targets());

    let (build, smoke) = steps
        .split_once("      - name: Smoke fuzz")
        .expect("fuzz job has a smoke step");
    let builds: Vec<_> = build.split("      - name: Build fuzz").skip(1).collect();
    assert_eq!(builds.len(), 2);
    for (build, slot) in builds.into_iter().zip(["first", "second"]) {
        assert!(build.contains("working-directory: fuzz"));
        assert!(build.contains(&format!("id: build_{slot}")));
        assert!(build.contains("continue-on-error: true"));
        assert!(build.contains(&format!("FUZZ_TARGET: ${{{{ matrix.{slot} }}}}")));
        assert!(build.contains(
            r#"cargo +"$(tr -d '[:space:]' < nightly.txt)" fuzz build --verbose "$FUZZ_TARGET""#
        ));
    }
    assert!(smoke.contains("sh scripts/ci/fuzz-smoke-pair.sh"));
    assert!(smoke.contains("steps.build_first.outcome"));
    assert!(smoke.contains("steps.build_second.outcome"));
}

#[test]
fn adr0055_i3_i4_job_inputs_and_docs_only() {
    let workflow = fuzz_job();
    assert!(workflow.contains("    needs: classify"));
    assert!(workflow.contains("    if: needs.classify.outputs.docs_only != 'true'"));
    for slot in ["first", "second"] {
        assert!(workflow.contains(&format!("name: fuzz-artifacts-${{{{ matrix.{slot} }}}}")));
        assert!(workflow.contains(&format!("path: fuzz/artifacts/${{{{ matrix.{slot} }}}}")));
    }
    let docs = include_str!("../.github/workflows/docs.yml");
    assert!(docs.contains("\n  adr:\n"));
    assert!(docs.contains("\n  docs:\n"));
}

#[test]
fn adr0055_i2_failed_target_does_not_hide_other_results() {
    use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("mktemp")
        .args(["-d", "/tmp/emet-fuzz-smoke.XXXXXX"])
        .output()
        .expect("make test directory");
    assert!(output.status.success());
    let directory = std::path::PathBuf::from(String::from_utf8(output.stdout).unwrap().trim());
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let temp = Temp(directory);
    fs::create_dir_all(temp.0.join("scripts/ci")).unwrap();
    fs::create_dir_all(temp.0.join("fuzz")).unwrap();
    let script = temp.0.join("scripts/ci/fuzz-smoke-pair.sh");
    fs::copy(root.join("scripts/ci/fuzz-smoke-pair.sh"), &script).expect("copy pair runner");
    let runner = temp.0.join("fuzz/run.sh");
    fs::write(
        &runner,
        r#"#!/bin/sh
set -eu
[ "$2" = 30 ]
printf 'ran %s\n' "$1"
case ",$FAIL_TARGETS," in
  *,"$1",*) exit 7 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(runner, fs::Permissions::from_mode(0o755)).unwrap();
    for (build_one, build_two, failing, expected) in [
        ("success", "success", "", [Some("alpha"), Some("omega")]),
        (
            "success",
            "success",
            "alpha",
            [Some("alpha"), Some("omega")],
        ),
        (
            "success",
            "success",
            "omega",
            [Some("alpha"), Some("omega")],
        ),
        (
            "success",
            "success",
            "alpha,omega",
            [Some("alpha"), Some("omega")],
        ),
        ("failure", "success", "", [None, Some("omega")]),
        ("success", "failure", "", [Some("alpha"), None]),
        ("failure", "failure", "", [None, None]),
    ] {
        let output = Command::new("sh")
            .arg(&script)
            .args(["alpha", "omega", build_one, build_two])
            .env("FAIL_TARGETS", failing)
            .output()
            .expect("run the pair");
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        let executed: Vec<_> = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("ran "))
            .collect();
        assert_eq!(executed, expected.into_iter().flatten().collect::<Vec<_>>());
        assert_eq!(
            output.status.success(),
            build_one == "success" && build_two == "success" && failing.is_empty(),
            "{stderr}"
        );
        for (target, build) in [("alpha", build_one), ("omega", build_two)] {
            if build == "failure" || failing.split(',').any(|name| name == target) {
                assert!(stderr.contains(&format!("fuzz {target}:")), "{stderr}");
            }
        }
    }
}
