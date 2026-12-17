use std::fs;
use std::path::Path;

use emet::explain::{
    ALLOCATED_CATEGORY_PREFIXES, DiagnosticRegistry, is_allocated_category_prefix, run_explain,
};

#[test]
fn adr0093_a1_roadmap_and_spec_updated() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let adr = fs::read_to_string(root.join("docs/adr/0093-diagnostic-code-prefix-allocation.md"))
        .expect("read ADR 0093");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("read roadmap");
    let specs = fs::read_to_string(root.join("docs/specifications.md")).expect("read specs");

    assert!(
        adr.lines().any(|line| line == "Status: accepted"),
        "ADR 0093 Status must be updated to accepted"
    );
    assert!(
        !roadmap.contains("`explain` 診断コードの先頭 2 桁割当"),
        "completed pending item must be removed from docs/roadmap.md"
    );
    assert!(
        specs.contains("adr/0093-diagnostic-code-prefix-allocation.md"),
        "docs/specifications.md must link to ADR 0093"
    );
    assert!(
        specs.contains("[ADR 0093: explain 診断コードの先頭 2 桁カテゴリ割当を確定する](adr/0093-diagnostic-code-prefix-allocation.md)（`accepted`）"),
        "docs/specifications.md ADR list must mark ADR 0093 as accepted"
    );
    for prefix in [
        "`00`", "`01`", "`02`", "`03`", "`04`", "`05`", "`06`", "`07`", "`08`", "`09`", "`10`",
    ] {
        assert!(
            specs.contains(prefix),
            "docs/specifications.md must document category prefix {prefix}"
        );
    }

    assert_eq!(
        ALLOCATED_CATEGORY_PREFIXES,
        &["01", "02", "03", "04", "07", "08", "09"]
    );
    for prefix in ALLOCATED_CATEGORY_PREFIXES {
        assert!(is_allocated_category_prefix(prefix));
    }
    for reserved in ["00", "05", "06", "10", "99"] {
        assert!(!is_allocated_category_prefix(reserved));
    }

    let registry = DiagnosticRegistry::builtin();
    let list_outcome = run_explain(registry, &[]);
    assert_eq!(list_outcome.exit_code, 0);
    assert!(list_outcome.stderr.is_empty());
    let allocated = ["E01", "E02", "E03", "E04", "E07", "E08", "E09"];
    for line in list_outcome.stdout.lines() {
        assert!(
            allocated.iter().any(|p| line.starts_with(p)),
            "explain list line must belong to allocated prefix: {line}"
        );
    }

    let detail = run_explain(registry, &["E01001".into(), "E09009".into()]);
    assert_eq!(detail.exit_code, 0);
    assert!(detail.stdout.contains("E01001:"));
    assert!(detail.stdout.contains("E09009:"));

    let reserved = run_explain(
        registry,
        &[
            "E00000".into(),
            "E05001".into(),
            "E06001".into(),
            "E10001".into(),
        ],
    );
    assert_eq!(reserved.exit_code, 2);
    assert!(reserved.stdout.is_empty());
    assert_eq!(reserved.stderr.lines().count(), 4);
}
