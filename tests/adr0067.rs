use std::fs;
use std::path::Path;

const TLA2TOOLS_URL: &str =
    "https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar";
const TLA2TOOLS_SHA256: &str = "936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88";

fn read_workflow() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/formal.yml");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

/// Lines of the `tlc` job: from `  tlc:` up to the next job at the same indentation.
fn tlc_job(yaml: &str) -> String {
    let is_job_header = |line: &str| {
        line.len() > 2
            && line.starts_with("  ")
            && !line[2..].starts_with(' ')
            && line.trim_end().ends_with(':')
    };
    yaml.lines()
        .skip_while(|line| line.trim_end() != "  tlc:")
        .enumerate()
        .take_while(|(i, line)| *i == 0 || !is_job_header(line))
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn adr0067_i1_tla2tools_v1_7_4_url_and_digest_gate_the_tlc_run() {
    let job = tlc_job(&read_workflow());
    assert!(!job.is_empty(), "formal.yml must define a `tlc` job");

    let url = job
        .find(TLA2TOOLS_URL)
        .expect("tlc job must download tla2tools.jar from the v1.7.4 release");
    let check = format!("printf '{TLA2TOOLS_SHA256}  %s\\n' \"$jar\" | sha256sum -c -");
    let verify = job
        .find(&check)
        .expect("tlc job must verify the v1.7.4 SHA-256 with `sha256sum -c`");
    let run = job
        .find("tlc2.TLC")
        .expect("tlc job must run the TLC model checker");

    assert!(url < verify, "the digest check must follow the download");
    assert!(verify < run, "the digest check must precede model checking");
    assert_eq!(
        job.matches("releases/download/").count(),
        1,
        "tlc job must download from exactly one release URL"
    );
}

#[test]
fn adr0067_i2_formal_workflow_never_references_rebuilt_v1_8_0() {
    let yaml = read_workflow();
    assert!(
        !yaml.contains("releases/download/v1.8.0/"),
        "formal.yml must not download from the v1.8.0 release, which upstream rebuilds from master"
    );
}
