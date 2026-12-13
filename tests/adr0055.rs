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
        .filter_map(|line| line.strip_prefix("          - "))
        .collect();
    assert_eq!(assigned.len(), 12);
    assert_eq!(assigned.into_iter().collect::<BTreeSet<_>>(), targets());

    let (build, smoke) = steps
        .split_once("      - name: Smoke fuzz")
        .expect("fuzz job has a smoke step");
    let (_, build) = build
        .split_once("      - name: Build fuzz")
        .expect("fuzz job measures a separate build step");
    assert!(build.contains("working-directory: fuzz"));
    assert!(build.contains("env:\n          FUZZ_TARGET: ${{ matrix.target }}"));
    assert!(build.contains(
        r#"cargo +"$(tr -d '[:space:]' < nightly.txt)" fuzz build --verbose "$FUZZ_TARGET""#
    ));
    assert!(smoke.contains("sh fuzz/run.sh ${{ matrix.target }} 30"));
}

#[test]
fn adr0055_i3_i4_job_inputs_and_docs_only() {
    let workflow = fuzz_job();
    assert!(workflow.contains("    needs: classify"));
    assert!(workflow.contains("    if: needs.classify.outputs.docs_only != 'true'"));
    assert!(workflow.contains("          name: fuzz-artifacts-${{ matrix.target }}"));
    assert!(workflow.contains("          path: fuzz/artifacts/${{ matrix.target }}"));
    let docs = include_str!("../.github/workflows/docs.yml");
    assert!(docs.contains("\n  adr:\n"));
    assert!(docs.contains("\n  docs:\n"));
}
