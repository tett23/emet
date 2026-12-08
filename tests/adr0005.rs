use std::process::Command;
use std::thread;

use emet::diagnostic::{
    ByteRange, Diagnostic, DiagnosticBag, DiagnosticCode, OutputFormat, RelatedSpan, Severity,
    SourceMap, Span, format_diagnostics, format_human, format_json_lines,
};
use emet::explain::{DiagnosticEntry, DiagnosticRegistry, run_explain};

fn sample_sources() -> SourceMap {
    SourceMap::new()
        .with(
            "src/alpha.emet",
            "add :: Int -> Int -> Int\nadd x y = x + \"bad\"\n",
        )
        .with("src/beta.emet", "flag :: Bool\nflag = 123\n")
}

fn make_independent_type_errors() -> Vec<Diagnostic> {
    let alpha_src = "add :: Int -> Int -> Int\nadd x y = x + \"bad\"\n";
    let beta_src = "flag :: Bool\nflag = 123\n";

    let alpha_start = alpha_src.find("\"bad\"").expect("alpha token");
    let alpha_end = alpha_start + "\"bad\"".len();
    let beta_start = beta_src.find("123").expect("beta token");
    let beta_end = beta_start + "123".len();

    vec![
        Diagnostic::error(
            DiagnosticCode::from_static("E02101"),
            Span::from_source("src/alpha.emet", alpha_src, alpha_start, alpha_end),
            "type mismatch: expected `Int`, found `String`",
        )
        .with_help("pass an `Int` expression as the right operand of `+`"),
        Diagnostic::error(
            DiagnosticCode::from_static("E02101"),
            Span::from_source("src/beta.emet", beta_src, beta_start, beta_end),
            "type mismatch: expected `Bool`, found `Nat`",
        )
        .with_help("use `True` or `False` for `Bool`"),
    ]
}

fn collect_in_workers(items: &[Diagnostic], jobs: usize) -> DiagnosticBag {
    assert!(jobs >= 1);
    let chunk_size = items.len().div_ceil(jobs);
    let chunks: Vec<&[Diagnostic]> = items.chunks(chunk_size).collect();

    thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .enumerate()
            .map(|(idx, chunk)| {
                scope.spawn(move || {
                    let mut local = DiagnosticBag::new();
                    // Vary iteration order by worker index to stress merge determinism.
                    if idx % 2 == 1 {
                        for diag in chunk.iter().rev() {
                            local.push(diag.clone());
                        }
                    } else {
                        for diag in chunk {
                            local.push(diag.clone());
                        }
                    }
                    local
                })
            })
            .collect();

        handles
            .into_iter()
            .map(|h| h.join().expect("worker panicked"))
            .fold(DiagnosticBag::new(), DiagnosticBag::merge)
    })
}

#[test]
fn adr0005_i1_diagnostic_content_and_order_are_deterministic_across_worker_counts() {
    let sources = sample_sources();
    let errors = make_independent_type_errors();
    let mut reversed = errors.clone();
    reversed.reverse();

    let bag_j1 = collect_in_workers(&errors, 1);
    let bag_j8 = collect_in_workers(&reversed, 8);

    let json_j1 = format_diagnostics(&bag_j1, &sources, OutputFormat::Json, false);
    let json_j8 = format_diagnostics(&bag_j8, &sources, OutputFormat::Json, false);
    assert_eq!(json_j1, json_j8);
    assert_eq!(json_j1.lines().count(), 2);

    let human_j1 = format_diagnostics(&bag_j1, &sources, OutputFormat::Human, false);
    let human_j8 = format_diagnostics(&bag_j8, &sources, OutputFormat::Human, false);
    assert_eq!(human_j1, human_j8);
}

#[test]
fn adr0005_i2_reports_all_independent_errors_without_stopping_at_first() {
    let src = "f :: Int -> Int\nf x = 1. + x\n  where\n    unused = 42\n";
    let lit_start = src.find("1.").expect("1.");
    let unused_start = src.find("unused").expect("unused");

    let mut bag = DiagnosticBag::new();
    bag.push(Diagnostic::error(
        DiagnosticCode::from_static("E01003"),
        Span::from_source("src/main.emet", src, lit_start, lit_start + 2),
        "invalid numeric literal `1.`",
    ));
    bag.push(Diagnostic::warning(
        DiagnosticCode::from_static("E02109"),
        Span::from_source("src/main.emet", src, unused_start, unused_start + 6),
        "unused `where` binding `unused`",
    ));
    for diag in make_independent_type_errors() {
        bag.push(diag);
    }

    let resolved = bag.resolve();
    assert_eq!(resolved.len(), 4);
    assert!(bag.has_errors(false));
}

#[test]
fn adr0005_i3_diagnostic_codes_causes_and_explain_entries_are_one_to_one() {
    let registry = DiagnosticRegistry::builtin();
    let entries = registry.entries();
    assert!(!entries.is_empty());

    let mut seen_codes = std::collections::BTreeSet::new();
    let mut seen_causes = std::collections::BTreeSet::new();
    for entry in entries {
        let code_str = entry.code.as_str();
        assert_eq!(code_str.len(), 6);
        assert!(code_str.starts_with('E'));
        assert!(code_str[1..].bytes().all(|b| b.is_ascii_digit()));
        assert!(!entry.title.trim().is_empty());
        assert!(!entry.cause.trim().is_empty());
        assert!(!entry.explanation.trim().is_empty());
        assert!(seen_codes.insert(entry.code), "duplicate code {code_str}");
        assert!(
            seen_causes.insert(entry.cause),
            "duplicate cause for {code_str}"
        );
    }

    // Registry builder must reject duplicate causes (one cause per code).
    let duplicate_cause_entries = vec![
        DiagnosticEntry {
            code: DiagnosticCode::from_static("E01001"),
            title: "First",
            cause: "same cause",
            explanation: "exp 1",
            example: "ex 1",
        },
        DiagnosticEntry {
            code: DiagnosticCode::from_static("E01002"),
            title: "Second",
            cause: "same cause",
            explanation: "exp 2",
            example: "ex 2",
        },
    ];
    assert!(DiagnosticRegistry::from_entries(duplicate_cause_entries).is_err());

    // `emet explain` with no arguments lists all registered codes and titles one per line.
    let outcome = run_explain(registry, &[]);
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.stderr.is_empty());
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    assert_eq!(lines.len(), entries.len());
    for (line, entry) in lines.iter().zip(entries.iter()) {
        assert!(line.contains(entry.code.as_str()));
        assert!(line.contains(entry.title));
    }
}

#[test]
fn adr0005_i4_explain_deduplicates_and_returns_exit_2_on_invalid_codes() {
    // Code format validation rules (`^E[0-9]{5}$` strict, `[Ee][0-9]{5}` normalized).
    assert!(DiagnosticCode::parse("E01001").is_ok());
    assert!(DiagnosticCode::parse("e01001").is_err());
    assert!(DiagnosticCode::parse("E9999").is_err());
    assert!(DiagnosticCode::parse("E010010").is_err());
    assert!(DiagnosticCode::parse("G01001").is_err());
    assert!(DiagnosticCode::parse("E0100A").is_err());
    assert!(DiagnosticCode::parse("").is_err());
    assert_eq!(
        DiagnosticCode::parse_normalized("e01001").map(|c| c.as_str().to_owned()),
        Ok("E01001".to_owned())
    );

    let registry = DiagnosticRegistry::builtin();

    // Boundary input: `emet explain E01001 e01001` -> deduplicated to 1 section.
    let dedup = run_explain(registry, &["E01001".into(), "e01001".into()]);
    assert_eq!(dedup.exit_code, 0);
    assert!(dedup.stderr.is_empty());
    assert_eq!(dedup.stdout.matches("E01001:").count(), 1);

    // Boundary input: `emet explain E01001 E9999 E00000` -> valid on stdout, 2 lines on stderr, exit 2.
    let mixed = run_explain(
        registry,
        &["E01001".into(), "E9999".into(), "E00000".into()],
    );
    assert_eq!(mixed.exit_code, 2);
    assert!(mixed.stdout.contains("E01001"));
    assert!(!mixed.stdout.contains("E9999"));
    assert!(!mixed.stdout.contains("E00000"));
    let err_lines: Vec<&str> = mixed.stderr.lines().collect();
    assert_eq!(err_lines.len(), 2);
    assert!(err_lines[0].contains("E9999"));
    assert!(err_lines[1].contains("E00000"));
    assert!(!mixed.stderr.to_lowercase().contains("usage"));
}

#[test]
fn adr0005_a1_diagnostic_json_lines_schema_and_deterministic_order() {
    let src = "x :: Int\nx = \"日本語\"\n";
    let start = src.find("\"日本語\"").expect("utf8 token");
    let end = start + "\"日本語\"".len();
    let related_span = Span::from_source("src/test.emet", src, 0, 8);

    let diag = Diagnostic::error(
        DiagnosticCode::from_static("E02101"),
        Span::from_source("src/test.emet", src, start, end),
        "type mismatch: expected \"Int\", found \"String\"\nline2",
    )
    .with_help("change literal to an integer")
    .with_related(RelatedSpan::new(related_span, "declared as `Int` here"));
    assert_eq!(diag.severity(), Severity::Error);

    let json = format_json_lines(std::slice::from_ref(&diag));
    let lines: Vec<&str> = json.lines().collect();
    assert_eq!(lines.len(), 1);
    let line = lines[0];
    assert!(line.starts_with('{') && line.ends_with('}'));
    assert!(line.contains("\"code\":\"E02101\""));
    assert!(line.contains("\"severity\":\"error\""));
    assert!(line.contains("\"file\":\"src/test.emet\""));
    assert!(line.contains(&format!("\"start\":{start}")));
    assert!(line.contains(&format!("\"end\":{end}")));
    assert!(line.contains("\\nline2"));
    assert!(line.contains("\\\"Int\\\""));
    assert!(line.contains("\"related\":[{"));

    let mut sources = SourceMap::new();
    sources.insert("src/test.emet", src);
    let human = format_human(&[diag], &sources, false);
    assert!(
        !human.contains('\x1b'),
        "human output without color must not contain ANSI escapes"
    );
    assert!(human.contains("error[E02101]"));
    assert!(human.contains("src/test.emet:2:5"));
    assert!(human.contains("help: change literal to an integer"));
}

#[test]
fn adr0005_a2_cascading_secondary_errors_from_primary_cause_are_suppressed() {
    let primary = Diagnostic::error(
        DiagnosticCode::from_static("E01005"),
        Span::new("src/a.emet", 1, 1, ByteRange::new(0, 10)),
        "missing top-level type signature for `broken`",
    )
    .with_root_cause("def:broken");

    let secondary = Diagnostic::error(
        DiagnosticCode::from_static("E02102"),
        Span::new("src/a.emet", 5, 10, ByteRange::new(50, 56)),
        "cannot infer type from failed definition `broken`",
    )
    .with_root_cause("def:chain")
    .derived_from("def:broken");

    let transitive = Diagnostic::error(
        DiagnosticCode::from_static("E02101"),
        Span::new("src/b.emet", 3, 5, ByteRange::new(20, 25)),
        "cascading mismatch from `chain`",
    )
    .derived_from("def:chain");

    let independent = Diagnostic::error(
        DiagnosticCode::from_static("E02101"),
        Span::new("src/c.emet", 2, 1, ByteRange::new(10, 15)),
        "independent type mismatch in `other`",
    );

    // Even when secondary diagnostics arrive before primary, suppression is identical.
    let mut bag = DiagnosticBag::new();
    bag.push(transitive);
    bag.push(secondary);
    bag.push(independent.clone());
    bag.push(primary.clone());

    let resolved = bag.resolve();
    assert_eq!(resolved.len(), 2);
    assert_eq!(resolved[0].span().file, "src/a.emet");
    assert_eq!(resolved[1].span().file, "src/c.emet");
    assert_eq!(resolved[1], independent);

    // Without the primary error, a diagnostic is not suppressed.
    let mut bag_no_primary = DiagnosticBag::new();
    bag_no_primary.push(
        Diagnostic::error(
            DiagnosticCode::from_static("E02102"),
            Span::new("src/a.emet", 5, 10, ByteRange::new(50, 56)),
            "unbound identifier `broken`",
        )
        .derived_from("def:broken"),
    );
    assert_eq!(bag_no_primary.resolve().len(), 1);
}

#[test]
fn adr0005_a3_explain_cli_all_branches_and_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_emet");

    // `--version`
    let ver = Command::new(bin)
        .arg("--version")
        .output()
        .expect("run --version");
    assert_eq!(ver.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&ver.stdout).starts_with("emet "));
    assert!(ver.stderr.is_empty());

    // `emet` / `--help` / `help` / `help explain` / `explain --help`
    let no_args = Command::new(bin).output().expect("run no args");
    assert_eq!(no_args.status.code(), Some(0));
    assert!(no_args.stderr.is_empty());

    let help = Command::new(bin)
        .arg("--help")
        .output()
        .expect("run --help");
    assert_eq!(help.status.code(), Some(0));
    assert_eq!(help.stdout, no_args.stdout);
    assert!(String::from_utf8_lossy(&help.stdout).contains("explain"));
    assert!(help.stderr.is_empty());

    let help_cmd = Command::new(bin).arg("help").output().expect("run help");
    assert_eq!(help_cmd.status.code(), Some(0));
    assert_eq!(help_cmd.stdout, help.stdout);
    assert!(help_cmd.stderr.is_empty());

    let help_explain = Command::new(bin)
        .args(["help", "explain"])
        .output()
        .expect("run help explain");
    assert_eq!(help_explain.status.code(), Some(0));
    assert!(help_explain.stderr.is_empty());

    let explain_help = Command::new(bin)
        .args(["explain", "--help"])
        .output()
        .expect("run explain --help");
    assert_eq!(explain_help.status.code(), Some(0));
    assert_eq!(explain_help.stdout, help_explain.stdout);
    assert!(explain_help.stderr.is_empty());

    // `emet explain` (no args)
    let list = Command::new(bin)
        .arg("explain")
        .output()
        .expect("run explain");
    assert_eq!(list.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&list.stdout).contains("E01001"));
    assert!(list.stderr.is_empty());

    // `emet explain E02101 E01001` (order preserved, separated by single blank line)
    let multi = Command::new(bin)
        .args(["explain", "E02101", "E01001"])
        .output()
        .expect("run explain multi");
    assert_eq!(multi.status.code(), Some(0));
    let multi_out = String::from_utf8_lossy(&multi.stdout);
    let pos_2101 = multi_out.find("E02101").expect("E02101");
    let pos_1001 = multi_out.find("E01001").expect("E01001");
    assert!(pos_2101 < pos_1001, "CLI order must be preserved");
    assert!(multi_out.contains("\n\n"));
    assert!(!multi_out.contains("\n\n\n"));
    assert!(multi.stderr.is_empty());

    // `emet explain E01001 e01001` (deduplication)
    let dedup = Command::new(bin)
        .args(["explain", "E01001", "e01001"])
        .output()
        .expect("run explain dedup");
    assert_eq!(dedup.status.code(), Some(0));
    let dedup_out = String::from_utf8_lossy(&dedup.stdout);
    assert_eq!(dedup_out.matches("E01001:").count(), 1);
    assert!(dedup.stderr.is_empty());

    // `emet explain E01001 E9999 E00000` (mixed valid + invalid + unknown -> exit 2, no usage)
    let bad = Command::new(bin)
        .args(["explain", "E01001", "E9999", "E00000"])
        .output()
        .expect("run explain bad");
    assert_eq!(bad.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bad.stdout).contains("E01001"));
    let bad_err = String::from_utf8_lossy(&bad.stderr);
    assert_eq!(bad_err.lines().count(), 2);
    assert!(bad_err.contains("E9999"));
    assert!(bad_err.contains("E00000"));
    assert!(!bad_err.to_lowercase().contains("usage"));

    // Unknown subcommand, unknown flag, and unknown help target -> exit 2, stderr only
    for bad_args in [
        vec!["no-such-cmd"],
        vec!["--no-such-flag"],
        vec!["explain", "--no-such-flag"],
        vec!["help", "no-such-cmd"],
    ] {
        let out = Command::new(bin)
            .args(&bad_args)
            .output()
            .expect("run invalid cli");
        assert_eq!(out.status.code(), Some(2), "args: {bad_args:?}");
        assert!(out.stdout.is_empty(), "args: {bad_args:?}");
        assert!(!out.stderr.is_empty(), "args: {bad_args:?}");
    }
}
