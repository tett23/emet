use emet::json::{JsonValue, parse_json};
use emet::run_cli;

fn run_cli_captured(args: &[&str]) -> (i32, String, String) {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run_cli(&owned, &mut stdout, &mut stderr);
    (
        code,
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[test]
fn adr0107_i1_no_args_outputs_global_help_with_ai_hint() {
    let (code, stdout, stderr) = run_cli_captured(&[]);
    assert_eq!(code, 0, "expected exit 0, stderr: {stderr}");
    assert!(stderr.is_empty(), "expected empty stderr: {stderr}");
    assert!(
        stdout.contains("Subcommands:"),
        "expected Subcommands section in stdout:\n{stdout}"
    );
    for sub in [
        "build", "check", "test", "repl", "lint", "fmt", "lsp", "explain", "help",
    ] {
        assert!(stdout.contains(sub), "missing subcommand `{sub}`");
    }
    assert!(
        stdout.contains("AI Help:"),
        "expected AI Help section in stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("emet help [<SUBCOMMAND>...] --ai"),
        "expected `--ai` hint in stdout:\n{stdout}"
    );

    let (h_code, h_out, h_err) = run_cli_captured(&["--help"]);
    assert_eq!(h_code, 0);
    assert!(h_err.is_empty());
    assert_eq!(stdout, h_out);
}

#[test]
fn adr0107_i2_help_defaults_to_human_and_rejects_conflicting_flags() {
    let (d_code, d_out, d_err) = run_cli_captured(&["help"]);
    let (h_code, h_out, h_err) = run_cli_captured(&["help", "--human"]);
    assert_eq!(d_code, 0);
    assert_eq!(h_code, 0);
    assert!(d_err.is_empty());
    assert!(h_err.is_empty());
    assert_eq!(d_out, h_out);

    let (t_code, t_out, t_err) = run_cli_captured(&["help", "test"]);
    let (th_code, th_out, th_err) = run_cli_captured(&["help", "test", "--human"]);
    assert_eq!(t_code, 0);
    assert_eq!(th_code, 0);
    assert!(t_err.is_empty());
    assert!(th_err.is_empty());
    assert_eq!(t_out, th_out);
    assert!(
        t_out.contains("Subcommands:"),
        "test help missing Subcommands:\n{t_out}"
    );
    assert!(
        t_out.contains("timings"),
        "test help missing timings:\n{t_out}"
    );

    let (hh_code, hh_out, hh_err) = run_cli_captured(&["help", "--help"]);
    assert_eq!(hh_code, 0);
    assert!(hh_err.is_empty());
    assert!(hh_out.contains("--human"));
    assert!(hh_out.contains("--ai"));

    let (c_code, c_out, c_err) = run_cli_captured(&["help", "--human", "--ai"]);
    assert_ne!(c_code, 0, "conflicting --human --ai must fail");
    assert!(
        c_out.is_empty(),
        "stdout must be empty on conflict: {c_out}"
    );
    assert!(!c_err.is_empty(), "stderr must report conflict error");

    let (c2_code, c2_out, c2_err) = run_cli_captured(&["help", "--ai", "test", "--human"]);
    assert_ne!(c2_code, 0);
    assert!(c2_out.is_empty());
    assert!(!c2_err.is_empty());
}

fn assert_common_ai_schema(doc: &JsonValue, expected_path: &[&str]) {
    assert_eq!(
        doc.get("schema_version").and_then(JsonValue::as_str),
        Some("1")
    );
    let expected_cmd = *expected_path.last().expect("non-empty path");
    assert_eq!(
        doc.get("command").and_then(JsonValue::as_str),
        Some(expected_cmd)
    );
    let path_arr = doc
        .get("path")
        .and_then(JsonValue::as_array)
        .expect("path array");
    let got_path: Vec<&str> = path_arr
        .iter()
        .map(|v| v.as_str().expect("string path segment"))
        .collect();
    assert_eq!(got_path, expected_path);
    assert!(doc.get("about").is_some());
    assert!(
        doc.get("usage")
            .and_then(JsonValue::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    assert!(doc.get("args").and_then(JsonValue::as_array).is_some());
    assert!(doc.get("options").and_then(JsonValue::as_array).is_some());
    assert!(
        doc.get("subcommands")
            .and_then(JsonValue::as_array)
            .is_some()
    );
    assert!(doc.get("examples").and_then(JsonValue::as_array).is_some());
}

#[test]
fn adr0107_i3_help_ai_outputs_valid_json_for_root_and_nested_subcommands() {
    // Root `emet help --ai`
    let (r_code, r_out, r_err) = run_cli_captured(&["help", "--ai"]);
    assert_eq!(r_code, 0, "stderr: {r_err}");
    assert!(r_err.is_empty());
    let r_doc = parse_json(&r_out).expect("valid JSON for root");
    assert_common_ai_schema(&r_doc, &["emet"]);
    let root_subs: Vec<&str> = r_doc
        .get("subcommands")
        .and_then(JsonValue::as_array)
        .expect("subcommands")
        .iter()
        .filter_map(|s| s.get("name").and_then(JsonValue::as_str))
        .collect();
    for expected in [
        "build", "check", "test", "repl", "lint", "fmt", "lsp", "explain", "help",
    ] {
        assert!(
            root_subs.contains(&expected),
            "root --ai subcommands missing `{expected}`: {root_subs:?}"
        );
    }

    // Top-level `emet help build --ai`
    let (b_code, b_out, b_err) = run_cli_captured(&["help", "build", "--ai"]);
    assert_eq!(b_code, 0, "stderr: {b_err}");
    assert!(b_err.is_empty());
    let b_doc = parse_json(&b_out).expect("valid JSON for build");
    assert_common_ai_schema(&b_doc, &["emet", "build"]);
    assert!(
        !b_doc
            .get("options")
            .and_then(JsonValue::as_array)
            .expect("options")
            .is_empty()
    );

    // Nested `emet help test timings --ai` (and `--ai` before subcommands)
    let (tt_code, tt_out, tt_err) = run_cli_captured(&["help", "test", "timings", "--ai"]);
    assert_eq!(tt_code, 0, "stderr: {tt_err}");
    assert!(tt_err.is_empty());
    let tt_doc = parse_json(&tt_out).expect("valid JSON for test timings");
    assert_common_ai_schema(&tt_doc, &["emet", "test", "timings"]);
    let tt_opts: Vec<Option<&str>> = tt_doc
        .get("options")
        .and_then(JsonValue::as_array)
        .expect("options")
        .iter()
        .map(|o| o.get("long").and_then(JsonValue::as_str))
        .collect();
    assert!(tt_opts.contains(&Some("timings-file")));
    assert!(tt_opts.contains(&Some("format")));
    assert!(
        !tt_doc
            .get("examples")
            .and_then(JsonValue::as_array)
            .expect("examples")
            .is_empty()
    );

    let (tt2_code, tt2_out, tt2_err) = run_cli_captured(&["help", "--ai", "test", "timings"]);
    assert_eq!(tt2_code, 0, "stderr: {tt2_err}");
    assert!(tt2_err.is_empty());
    assert_eq!(tt_out, tt2_out);

    // Nested human help: `emet help test timings` == `emet test timings --help`
    let (th1_code, th1_out, th1_err) = run_cli_captured(&["help", "test", "timings"]);
    let (th2_code, th2_out, th2_err) = run_cli_captured(&["test", "timings", "--help"]);
    assert_eq!(th1_code, 0);
    assert_eq!(th2_code, 0);
    assert!(th1_err.is_empty());
    assert!(th2_err.is_empty());
    assert_eq!(th1_out, th2_out);

    // Consistency with `<sub> --help` for all top-level subcommands
    for sub in [
        "build", "check", "test", "repl", "lint", "fmt", "lsp", "explain", "help",
    ] {
        let (h1_c, h1_o, h1_e) = run_cli_captured(&["help", sub]);
        let (h2_c, h2_o, h2_e) = run_cli_captured(&[sub, "--help"]);
        assert_eq!(h1_c, 0);
        assert_eq!(h2_c, 0);
        assert!(h1_e.is_empty());
        assert!(h2_e.is_empty());
        assert_eq!(h1_o, h2_o, "help mismatch for `{sub}`");
    }
}

#[test]
fn adr0107_i4_help_unknown_subcommand_fails_with_nonzero_exit() {
    for args in [
        &["help", "unknown-cmd"][..],
        &["help", "unknown-cmd", "--ai"][..],
        &["help", "test", "unknown-sub"][..],
        &["help", "test", "unknown-sub", "--ai"][..],
        &["help", "build", "extra", "--human"][..],
    ] {
        let (code, stdout, stderr) = run_cli_captured(args);
        assert_ne!(code, 0, "expected nonzero exit for {args:?}");
        assert!(
            stdout.is_empty(),
            "expected empty stdout for {args:?}, got: {stdout}"
        );
        assert!(!stderr.is_empty(), "expected non-empty stderr for {args:?}");
    }
}
