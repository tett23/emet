use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use emet::diagnostic::{ByteRange, DiagnosticBag, Span};
use emet::json::{JsonValue, parse_json};
use emet::lsp::{
    LspServer, Utf16LineIndex, lsp_pos_to_utf8_offset, recover_parsed_prefix,
    utf8_offset_to_lsp_pos,
};
use emet::module::{ModuleId, PackageOrigin};
use emet::scope::resolve_module_scope;
use emet::syntax::parse_module;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("emet-adr0030-{label}-{}-{id}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rpc_req(id: i64, method: &str, params: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("id".into(), JsonValue::Number(id.to_string())),
        ("method".into(), JsonValue::String(method.to_owned())),
        ("params".into(), params),
    ])
}

fn rpc_notif(method: &str, params: JsonValue) -> JsonValue {
    JsonValue::Object(vec![
        ("jsonrpc".into(), JsonValue::String("2.0".into())),
        ("method".into(), JsonValue::String(method.to_owned())),
        ("params".into(), params),
    ])
}

fn td_id(uri: &str) -> JsonValue {
    JsonValue::Object(vec![("uri".into(), JsonValue::String(uri.to_owned()))])
}

fn pos_json(line: usize, ch: usize) -> JsonValue {
    JsonValue::Object(vec![
        ("line".into(), JsonValue::Number(line.to_string())),
        ("character".into(), JsonValue::Number(ch.to_string())),
    ])
}

fn did_open(uri: &str, version: i64, text: &str) -> JsonValue {
    rpc_notif(
        "textDocument/didOpen",
        JsonValue::Object(vec![(
            "textDocument".into(),
            JsonValue::Object(vec![
                ("uri".into(), JsonValue::String(uri.to_owned())),
                ("languageId".into(), JsonValue::String("emet".into())),
                ("version".into(), JsonValue::Number(version.to_string())),
                ("text".into(), JsonValue::String(text.to_owned())),
            ]),
        )]),
    )
}

fn did_change_full(uri: &str, version: i64, text: &str) -> JsonValue {
    rpc_notif(
        "textDocument/didChange",
        JsonValue::Object(vec![
            (
                "textDocument".into(),
                JsonValue::Object(vec![
                    ("uri".into(), JsonValue::String(uri.to_owned())),
                    ("version".into(), JsonValue::Number(version.to_string())),
                ]),
            ),
            (
                "contentChanges".into(),
                JsonValue::Array(vec![JsonValue::Object(vec![(
                    "text".into(),
                    JsonValue::String(text.to_owned()),
                )])]),
            ),
        ]),
    )
}

#[test]
fn adr0060_i2_lsp_budget_fixture_keeps_202_lines_and_100_functions() {
    let root = repo_root();
    let fixture_path = root.join("tests/fixtures/lsp_bench_202.emet");
    let fixture =
        fs::read_to_string(&fixture_path).expect("read tests/fixtures/lsp_bench_202.emet");
    assert_eq!(fixture.lines().count(), 202, "fixture must be 202 lines");

    let mut bag = DiagnosticBag::new();
    let module = parse_module("lsp_bench_202.emet", &fixture, &mut bag).expect("fixture parses");
    assert!(!bag.has_errors(false), "fixture must parse cleanly");
    let fun_eq_count = module
        .decls
        .iter()
        .filter(|d| matches!(d.node, emet::syntax::Decl::FunEq(_)))
        .count();
    assert_eq!(
        fun_eq_count, 100,
        "fixture must contain 100 top-level functions"
    );
}

#[test]
fn adr0030_i2_lsp_optimizations_preserve_utf16_diagnostics_tokens_and_queries() {
    let samples = [
        "",
        "ascii only\nline two\n",
        "-- 😀あ\r\nval :: Int\r\nval = 1\r\n",
        "𝄞\r\na😀bあc\n\r\nend",
        "trailing cr\r",
    ];
    for s in samples {
        let index = Utf16LineIndex::new(s);
        for off in 0..=s.len() {
            let expected = utf8_offset_to_lsp_pos(s, off);
            assert_eq!(
                index.utf8_to_lsp_pos(s, off),
                expected,
                "Utf16LineIndex mismatch for {s:?} at {off}"
            );
            // Round-trip at char boundaries (skipping LF immediately after CR).
            if s.is_char_boundary(off) {
                let is_crlf_lf = off > 0
                    && s.as_bytes().get(off) == Some(&b'\n')
                    && s.as_bytes()[off - 1] == b'\r';
                if !is_crlf_lf {
                    let back = lsp_pos_to_utf8_offset(s, expected.0, expected.1);
                    assert_eq!(back, off, "roundtrip mismatch for {s:?} at {off}");
                    assert_eq!(
                        index.lsp_pos_to_utf8_offset(expected.0, expected.1),
                        off,
                        "Utf16LineIndex roundtrip mismatch for {s:?} at {off}"
                    );
                }
            }
        }
        let line_count = s.split('\n').count();
        for line in 0..=line_count + 1 {
            for ch in 0..=16 {
                let expected_off = lsp_pos_to_utf8_offset(s, line, ch);
                let indexed_off = index.lsp_pos_to_utf8_offset(line, ch);
                assert_eq!(
                    indexed_off, expected_off,
                    "Utf16LineIndex lsp_pos_to_utf8_offset mismatch for {s:?} at ({line}, {ch})"
                );
                assert!(s.is_char_boundary(indexed_off) && indexed_off <= s.len());
            }
        }
    }

    // Verify recovery finds longest valid prefix even when syntax error occurs in middle or tail.
    let mut mixed_src = String::new();
    for i in 1..=20 {
        mixed_src.push_str(&format!("f{i} :: Int -> Int\nf{i} x = x + {i}\n"));
    }
    mixed_src.push_str("broken :: Int ->\nbroken x = (\n");
    mixed_src.push_str("after :: Int -> Int\nafter x = x\n");
    let recovered = recover_parsed_prefix("file:///mixed.emet", &mixed_src);
    assert!(recovered.syntax_errors.has_errors(false));
    let f20_recovered = recovered
        .module
        .decls
        .iter()
        .any(|d| matches!(&d.node, emet::syntax::Decl::FunEq(eq) if eq.name == "f20"));
    assert!(
        f20_recovered,
        "recover_parsed_prefix must recover all 20 valid functions before broken decl"
    );

    // Verify diagnostics, semanticTokens, hover, and completion on BMP + surrogate pairs.
    let emoji_src = "\
-- 😀あ header
greet :: Int -> String
greet x = \"😀\" ++ show x
";
    let mut lsp = LspServer::new();
    let uri = "file:///emoji.emet";
    let notifs = lsp.handle_message(&did_open(uri, 1, emoji_src));
    assert_eq!(notifs.len(), 1);
    let diags = notifs[0]
        .get("params")
        .and_then(|p| p.get("diagnostics"))
        .and_then(JsonValue::as_array)
        .expect("diagnostics array");
    // Private `greet` triggers unused-private warning on line 2 (`greet x = ...`).
    assert!(
        !diags.is_empty(),
        "expected unused private warning diagnostic"
    );

    // Hover on `show` on line 2 (`greet x = "😀" ++ show x`).
    let line2 = emoji_src.lines().nth(2).expect("line 2");
    let show_byte = line2.find("show").expect("show");
    let show_col: usize = line2[..show_byte].chars().map(char::len_utf16).sum();
    let hover = lsp.handle_message(&rpc_req(
        1,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(2, show_col)),
        ]),
    ));
    let hover_text = hover[0]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(JsonValue::as_str)
        .expect("hover text on `show`");
    assert!(hover_text.contains("show"), "got: {hover_text}");

    let sem = lsp.handle_message(&rpc_req(
        2,
        "textDocument/semanticTokens/full",
        JsonValue::Object(vec![("textDocument".into(), td_id(uri))]),
    ));
    let data = sem[0]
        .get("result")
        .and_then(|r| r.get("data"))
        .and_then(JsonValue::as_array)
        .expect("semantic tokens data");
    assert_eq!(data.len() % 5, 0);
    assert!(!data.is_empty());

    let comp = lsp.handle_message(&rpc_req(
        3,
        "textDocument/completion",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(2, show_col + 2)),
        ]),
    ));
    let items = comp[0]
        .get("result")
        .and_then(|r| r.get("items"))
        .and_then(JsonValue::as_array)
        .expect("completion items");
    assert!(
        items
            .iter()
            .any(|i| i.get("label").and_then(JsonValue::as_str) == Some("show")),
        "expected `show` in completions"
    );
}

fn workflow_job(workflow: &str, job: &str) -> String {
    let marker = format!("\n  {job}:\n");
    let (_, steps) = workflow
        .split_once(&marker)
        .unwrap_or_else(|| panic!("missing workflow job `{job}`"));
    steps
        .lines()
        .take_while(|line| !line.starts_with("  ") || line.starts_with("   "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn adr0053_i1_test_target_partition() {
    let root = repo_root();
    let fixtures = Command::new("sh")
        .arg("scripts/ci/test-native-test-targets.sh")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(fixtures.status.success(), "{fixtures:?}");

    let metadata = Command::new("cargo")
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(metadata.status.success(), "{metadata:?}");
    let json = parse_json(&String::from_utf8(metadata.stdout).unwrap()).unwrap();
    let manifest = format!(
        "{}/Cargo.toml",
        json.get("workspace_root").unwrap().as_str().unwrap()
    );
    let package = json
        .get("packages")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|pkg| pkg.get("manifest_path").and_then(JsonValue::as_str) == Some(&manifest))
        .unwrap();
    let mut expected: Vec<&str> = package
        .get("targets")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter(|target| {
            target
                .get("kind")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .any(|kind| kind.as_str() == Some("test"))
        })
        .map(|target| target.get("name").unwrap().as_str().unwrap())
        .collect();
    expected.sort_unstable();

    let mut actual = Vec::new();
    for shard in [
        "0",
        "1",
        "wasi-core",
        "wasi-regressions",
        "stdlib-native",
        "stdlib-wasm",
    ] {
        let output = Command::new("sh")
            .args(["scripts/ci/native-test-targets.sh", "list", shard])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(output.status.success(), "shard {shard}: {output:?}");
        actual.extend(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .map(str::to_owned),
        );
    }
    actual.sort_unstable();
    assert_eq!(
        actual, expected,
        "every Cargo integration test must be selected exactly once"
    );
}

#[test]
fn adr0060_i1_i2_i3_host_build_layout() {
    let output = Command::new("sh")
        .arg("scripts/ci/test-host-build-layout.sh")
        .current_dir(repo_root())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn adr0053_i2_i3_job_inputs() {
    let root = repo_root();
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    for name in [
        "rust-lint",
        "rust-test",
        "rust-integration",
        "rust-wasi-core",
        "rust-wasi-regressions",
        "rust-lsp-budget",
    ] {
        let job = workflow_job(&ci_yml, name);
        assert!(
            job.lines().any(|line| line == "    needs: classify"),
            "{name}"
        );
        assert!(job.contains("actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9"));
        assert!(job.contains(
            "path: |\n            ~/.cargo/registry\n            ~/.cargo/git\n          key:"
        ));
        assert!(job.contains("runner.os") && job.contains("runner.arch"));
        assert!(job.contains("hashFiles('rust-toolchain.toml', 'Cargo.lock')"));
    }

    let lint = workflow_job(&ci_yml, "rust-lint");
    assert!(lint.contains("rustc --version && cargo fmt --version && cargo clippy --version"));
    assert!(lint.contains("cargo fmt --check"));
    assert!(lint.contains("cargo clippy --all-targets --locked -- -D warnings"));
    assert!(
        workflow_job(&ci_yml, "rust-test")
            .contains("cargo test --locked --lib --bins --examples --benches")
    );

    let integration = workflow_job(&ci_yml, "rust-integration");
    assert!(integration.contains("shard: [0, 1]"));
    assert!(integration.contains("sh scripts/ci/install-wasmtime.sh"));
    assert!(integration.contains("sh scripts/ci/native-test-targets.sh run ${{ matrix.shard }}"));
    let lsp = workflow_job(&ci_yml, "rust-lsp-budget");
    assert!(
        lsp.contains("\n    env:\n      EMET_BIN: ${{ github.workspace }}/target/release/emet")
    );
    let build = lsp
        .find("cargo build --release --locked --bin emet")
        .unwrap();
    let validation = lsp
        .find("sh scripts/ci/validate-budgets.sh .budget-tools/bin/budget-check")
        .unwrap();
    assert!(build < validation);
    assert!(!lsp.contains("native-test-targets.sh"));
    assert!(lsp.contains("ref: 9b9e3f3e339ab69e0baf942d7d4a73359d11c3ea"));

    let musl = workflow_job(&ci_yml, "rust-musl");
    for preserved in [
        "x86_64-unknown-linux-musl",
        "+crt-static",
        "for lib in libc libssl libcrypto libresolv",
        "--test adr0007 --test adr0010",
    ] {
        assert!(musl.contains(preserved), "musl lost `{preserved}`");
    }

    assert_all_uses_pinned_to_40_hex(&ci_yml, "ci.yml");
}

fn workflow_steps(job: &str) -> Vec<String> {
    let (_, steps) = job
        .split_once("\n    steps:\n")
        .expect("workflow job without steps");
    steps
        .split("\n      - ")
        .map(|step| step.trim_start_matches("      - ").to_owned())
        .collect()
}

fn workflow_step<'a>(steps: &'a [String], needle: &str) -> &'a str {
    let found: Vec<&String> = steps.iter().filter(|step| step.contains(needle)).collect();
    assert_eq!(found.len(), 1, "expected one step with `{needle}`");
    found[0]
}

fn native_target_check(name: &str) {
    let output = Command::new("sh")
        .args(["scripts/ci/test-native-test-targets.sh", name])
        .current_dir(repo_root())
        .output()
        .unwrap();
    assert!(output.status.success(), "{name}: {output:?}");
}

fn native_targets(shard: &str, weights: Option<&std::path::Path>) -> Vec<String> {
    let mut command = Command::new("sh");
    command
        .args(["scripts/ci/native-test-targets.sh", "list", shard])
        .current_dir(repo_root());
    if let Some(weights) = weights {
        command.env("EMET_TEST_WEIGHTS", weights);
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "shard {shard}: {output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn adr0065_i1_i2_i3_run_time_partition() {
    native_target_check("adr0065_i1_i2_i3_run_time_partition");

    // I3 on the current targets: an empty table gives the name-parity assignment.
    let tmp = TempDir::new("empty-weights");
    let empty = tmp.path.join("weights.tsv");
    fs::write(&empty, "# no weights\n").unwrap();
    let zero = native_targets("0", Some(&empty));
    let one = native_targets("1", Some(&empty));
    let mut names: Vec<String> = zero.iter().chain(&one).cloned().collect();
    names.sort_unstable();
    assert!(names.len() >= 2);
    let even: Vec<String> = names.iter().step_by(2).cloned().collect();
    let odd: Vec<String> = names.iter().skip(1).step_by(2).cloned().collect();
    assert_eq!(zero, even);
    assert_eq!(one, odd);

    // The committed table is valid, names each target once, and records its sources.
    let table =
        fs::read_to_string(repo_root().join("scripts/ci/integration-test-weights.tsv")).unwrap();
    assert!(table.contains("finished in"));
    assert!(
        table
            .lines()
            .any(|line| line.starts_with("#   ") && line.contains(": "))
    );
    let mut seen = std::collections::BTreeSet::new();
    for line in table
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let (name, weight) = line.split_once('\t').expect("name<TAB>weight");
        assert!(seen.insert(name.to_owned()), "duplicate weight for {name}");
        assert!(weight.parse::<u64>().unwrap() >= 1, "{line}");
    }
    let mut weighted = native_targets("0", None);
    weighted.extend(native_targets("1", None));
    weighted.sort_unstable();
    assert_eq!(weighted, names);
}

#[test]
fn adr0065_i4_dedicated_targets() {
    native_target_check("adr0065_i4_dedicated_targets");
    let mut ordinary = native_targets("0", None);
    ordinary.extend(native_targets("1", None));
    for dedicated in ["adr0037", "adr0038", "adr0039", "adr0040", "adr0041"] {
        assert!(
            !ordinary.iter().any(|name| name == dedicated),
            "{dedicated}"
        );
    }
}

#[test]
fn adr0065_i5_invalid_weight_table() {
    native_target_check("adr0065_i5_invalid_weight_table");
}

#[test]
fn adr0065_i6_test_profile_by_event() {
    native_target_check("adr0065_i6_test_profile_by_event");

    let ci_yml = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    let regressions = workflow_job(&ci_yml, "rust-wasi-regressions");
    let steps = workflow_steps(&regressions);
    let run = workflow_step(&steps, "native-test-targets.sh run wasi-regressions");
    assert!(
        run.contains(
            "EMET_TEST_PROFILE: ${{ github.event_name == 'pull_request' && 'dev' || '' }}"
        )
    );
    for name in ["rust-integration", "rust-wasi-core", "rust-test"] {
        assert!(
            !workflow_job(&ci_yml, name).contains("EMET_TEST_PROFILE"),
            "{name}"
        );
    }

    let musl = workflow_job(&ci_yml, "rust-musl");
    let steps = workflow_steps(&musl);
    let tests: Vec<&String> = steps
        .iter()
        .filter(|step| step.contains("--test adr0007 --test adr0010"))
        .collect();
    assert_eq!(tests.len(), 2);
    let pr = workflow_step(&steps, "if: github.event_name == 'pull_request'");
    assert!(pr.lines().any(|line| line.trim()
        == "RUSTFLAGS=\"-C target-feature=+crt-static\" cargo test --locked --profile dev --target x86_64-unknown-linux-musl --test adr0007 --test adr0010"));
    let push = workflow_step(&steps, "if: github.event_name != 'pull_request'");
    assert!(push.contains(
        "run: RUSTFLAGS=\"-C target-feature=+crt-static\" cargo test --locked --target x86_64-unknown-linux-musl --test adr0007 --test adr0010"
    ));
    assert!(!push.contains("--profile"));
}

#[test]
fn adr0065_i7_i8_musl_job_contents() {
    let root = repo_root();
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    let musl = workflow_job(&ci_yml, "rust-musl");
    assert!(
        !musl.contains("wasm32-wasip1"),
        "rust-musl must not build WASI"
    );
    assert!(
        musl.contains("    needs: classify\n    if: needs.classify.outputs.docs_only != 'true'")
    );
    let steps = workflow_steps(&musl);
    let build = workflow_step(&steps, "cargo build --locked --bin emet");
    assert!(build.contains(
        "RUSTFLAGS=\"-C target-feature=+crt-static\" cargo build --locked --bin emet --target x86_64-unknown-linux-musl"
    ));
    assert!(build.contains("ldd target/x86_64-unknown-linux-musl/debug/emet"));
    assert!(build.contains("for lib in libc libssl libcrypto libresolv"));
    assert!(
        !build.contains("if: "),
        "the binary checks run on every event"
    );
    for step in steps.iter().filter(|step| step.contains("cargo test")) {
        assert!(step.contains("RUSTFLAGS=\"-C target-feature=+crt-static\""));
        assert!(step.contains("--target x86_64-unknown-linux-musl --test adr0007 --test adr0010"));
    }

    let core = workflow_job(&ci_yml, "rust-wasi-core");
    assert!(core.contains("rustup target add wasm32-wasip1"));
    assert!(core.contains("sh scripts/ci/native-test-targets.sh run wasi-core"));
    let checks = fs::read_to_string(root.join("tests/adr0037.rs")).unwrap();
    for check in [
        "\"clippy\",\n            \"--target\",\n            \"wasm32-wasip1\",\n            \"--lib\",\n            \"--locked\",\n            \"--\",\n            \"-D\",\n            \"warnings\",",
        "&[\"build\", \"--target\", \"wasm32-wasip1\", \"--lib\", \"--locked\"],\n        Some(\"-D warnings\"),",
        "Command::new(\"ar\")\n        .arg(\"-t\")",
    ] {
        assert!(checks.contains(check), "rust-wasi-core lost `{check}`");
    }
}

#[test]
fn adr0065_i9_musl_library_reuse() {
    let root = repo_root();
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    let musl = workflow_job(&ci_yml, "rust-musl");
    let steps = workflow_steps(&musl);
    let pr = workflow_step(&steps, "if: github.event_name == 'pull_request'");
    let probe = pr
        .find("--test adr0007 --test adr0010 --no-run --message-format=json > \"$RUNNER_TEMP/musl-tests.jsonl\"")
        .unwrap();
    let check = pr
        .find("sh scripts/ci/musl-library-reuse.sh \"$RUNNER_TEMP/musl-tests.jsonl\"")
        .unwrap();
    assert!(pr.ends_with("--test adr0007 --test adr0010"));
    let run = pr.rfind("--test adr0007 --test adr0010").unwrap();
    assert!(probe < check && check < run);
    let build = steps
        .iter()
        .position(|step| step.contains("cargo build --locked --bin emet"))
        .unwrap();
    let tests = steps.iter().position(|step| step.as_str() == pr).unwrap();
    assert_eq!(tests, build + 1, "the PR tests follow the binary build");

    let tmp = TempDir::new("musl-reuse");
    let artifact = |name: &str, kind: &str, test: bool, fresh: bool| {
        format!(
            r#"{{"reason":"compiler-artifact","package_id":"path+file:///x#{name}@0.1.0","target":{{"name":"{name}","kind":["{kind}"]}},"profile":{{"test":{test}}},"fresh":{fresh}}}"#
        )
    };
    let finished = r#"{"reason":"build-finished","success":true}"#;
    for (label, lines, ok) in [
        (
            "fresh",
            vec![
                artifact("mimoid", "lib", false, true),
                artifact("emet", "rlib", false, true),
                artifact("adr0007", "test", true, false),
                finished.to_owned(),
            ],
            true,
        ),
        (
            "rebuilt",
            vec![
                artifact("emet", "rlib", false, false),
                artifact("adr0007", "test", true, false),
                finished.to_owned(),
            ],
            false,
        ),
        (
            "missing",
            vec![
                artifact("adr0007", "test", true, false),
                finished.to_owned(),
            ],
            false,
        ),
        (
            "failed",
            vec![
                artifact("emet", "rlib", false, true),
                r#"{"reason":"build-finished","success":false}"#.to_owned(),
            ],
            false,
        ),
    ] {
        let path = tmp.path.join(format!("{label}.jsonl"));
        fs::write(&path, lines.join("\n") + "\n").unwrap();
        let out = Command::new("sh")
            .arg("scripts/ci/musl-library-reuse.sh")
            .arg(&path)
            .current_dir(&root)
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok, "{label}: {out:?}");
    }
}

#[test]
fn adr0070_i2_i3_musl_rust_cache_unchanged() {
    let ci_yml = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    let musl = workflow_job(&ci_yml, "rust-musl");
    let steps = workflow_steps(&musl);
    let restore = workflow_step(&steps, "actions/cache/restore@");
    let key = restore
        .lines()
        .find_map(|line| line.trim().strip_prefix("key: "))
        .unwrap();
    assert!(key.contains("hashFiles('rust-toolchain.toml', 'Cargo.toml', 'Cargo.lock')"));
    assert!(
        !key.contains("src/**") && !key.contains("build.rs"),
        "{key}"
    );
    assert!(!restore.contains("restore-keys"));
    let save = workflow_step(&steps, "actions/cache/save@");
    assert!(save.contains("key: ${{ steps.musl-cache.outputs.cache-primary-key }}"));
    assert!(restore.starts_with("id: musl-cache\n"));
    let paths = "path: |\n            ~/.cargo/registry\n            ~/.cargo/git\n            target\n          key:";
    assert!(restore.contains(paths));
    assert!(save.contains(paths));
    // Emet ADR 0070 I3: the peg-hs cache step may use `actions/cache@`, but no
    // `actions/cache@` step caches the Rust paths.
    let rust_paths = [
        "~/.cargo/registry",
        "~/.cargo/git",
        "\n            target\n",
    ];
    assert!(
        steps
            .iter()
            .filter(|step| step.contains("actions/cache@"))
            .all(|step| rust_paths.iter().all(|path| !step.contains(path))),
        "{musl}"
    );
}

#[test]
fn adr0070_i1_musl_job_sets_up_peg_hs() {
    let ci_yml = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    let musl = workflow_job(&ci_yml, "rust-musl");
    let steps = workflow_steps(&musl);
    let cache = steps
        .iter()
        .position(|step| step.contains("actions/cache@") && step.contains("~/.cache/emet-peg-hs"))
        .expect("peg-hs cache step");
    assert!(steps[cache].contains(
        "key: ${{ runner.os }}-${{ runner.arch }}-peg-hs-${{ hashFiles('scripts/setup-peg-hs.sh', 'scripts/ci/peg-hs-env.sh') }}"
    ));
    let setup = steps
        .iter()
        .position(|step| {
            step.contains(
                "run: sh scripts/ci/peg-hs-env.sh cli \"$HOME/.cache/emet-peg-hs\" >> \"$GITHUB_ENV\"",
            )
        })
        .expect("peg-hs setup step");
    assert!(cache < setup);
    let tests: Vec<usize> = steps
        .iter()
        .enumerate()
        .filter(|(_, step)| step.contains("cargo test"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(tests.len(), 2);
    assert!(tests.iter().all(|t| setup < *t), "{musl}");
}

#[test]
fn adr0066_i3_i4_musl_cache_save_by_event() {
    let ci_yml = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    let musl = workflow_job(&ci_yml, "rust-musl");
    let steps = workflow_steps(&musl);
    let pin = "@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0";
    let restore = workflow_step(&steps, "actions/cache/restore@");
    assert!(restore.contains(&format!("uses: actions/cache/restore{pin}")));
    assert!(
        !restore.contains("if: "),
        "the cache is restored on every event"
    );
    let save = workflow_step(&steps, "actions/cache/save@");
    assert!(save.contains(&format!("uses: actions/cache/save{pin}")));
    assert!(save.starts_with(
        "name: Save static musl cache\n        if: github.event_name == 'push' && github.ref == 'refs/heads/main'\n"
    ));
    assert_eq!(steps.last().map(String::as_str), Some(save));
    assert!(!save.contains("continue-on-error"));
}

#[test]
fn adr0053_i4_adr0060_i4_docs_only() {
    let root = repo_root();
    let fixtures = Command::new("sh")
        .arg("scripts/ci/test-classify-changes.sh")
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(fixtures.status.success(), "{fixtures:?}");
    let ci_yml = fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    for name in [
        "rust-lint",
        "rust-test",
        "rust-integration",
        "rust-wasi-core",
        "rust-wasi-regressions",
        "rust-lsp-budget",
        "rust-musl",
    ] {
        let job = workflow_job(&ci_yml, name);
        assert!(
            job.contains("    needs: classify\n    if: needs.classify.outputs.docs_only != 'true'"),
            "{name}"
        );
    }
    let docs = fs::read_to_string(root.join(".github/workflows/docs.yml")).unwrap();
    for (name, check) in [
        ("adr", "tett23/adr-guard@"),
        ("docs", "scripts/ci/check-docs-links.sh"),
    ] {
        let job = workflow_job(&docs, name);
        assert!(job.contains(check));
        assert!(!job.contains("docs_only"));
    }
}

#[test]
fn adr0059_i2_i3_wasi_job_inputs() {
    let ci_yml = fs::read_to_string(repo_root().join(".github/workflows/ci.yml")).unwrap();
    for (name, shard) in [
        ("rust-wasi-core", "wasi-core"),
        ("rust-wasi-regressions", "wasi-regressions"),
    ] {
        let job = workflow_job(&ci_yml, name);
        assert!(
            job.contains("    needs: classify\n    if: needs.classify.outputs.docs_only != 'true'")
        );
        assert!(job.contains("rustup target add wasm32-wasip1"));
        assert!(job.contains(&format!("sh scripts/ci/native-test-targets.sh run {shard}")));
        assert!(!job.contains("CARGO_TARGET_DIR"));
    }
}

#[test]
fn adr0053_i5_latency() {
    let root = repo_root();
    let tmp = TempDir::new("split-ci-latency");
    let fixture = tmp.path.join("attempts.json");
    fs::write(&fixture, r#"
      [{"id":53, "created_at":"2026-12-13T00:00:00Z", "conclusion":"success", "jobs":[
        {"name":"classify", "conclusion":"success", "started_at":"2026-12-13T00:00:00Z", "completed_at":"2026-12-13T00:00:05Z"},
        {"name":"rust-test", "conclusion":"success", "started_at":"2026-12-13T00:00:08Z", "completed_at":"2026-12-13T00:00:48Z"},
        {"name":"rust-integration (0)", "conclusion":"success", "started_at":"2026-12-13T00:00:14Z", "completed_at":"2026-12-13T00:02:14Z"},
        {"name":"rust-wasi-tests", "conclusion":"success", "started_at":"2026-12-13T00:01:00Z", "completed_at":"2026-12-13T00:04:40Z"},
        {"name":"fuzz (syntax_fmt)", "conclusion":"skipped", "started_at":null, "completed_at":null}
      ]}]
    "#).unwrap();
    let out = Command::new("sh")
        .args(["scripts/ci/ci-latency.sh", "records"])
        .arg(fixture)
        .current_dir(root)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let json = parse_json(&String::from_utf8(out.stdout).unwrap()).unwrap();
    let run = &json.get("runs").unwrap().as_array().unwrap()[0];
    assert_eq!(
        run.get("job").and_then(JsonValue::as_str),
        Some("rust-wasi-tests")
    );
    assert_eq!(run.get("execution").and_then(JsonValue::as_u64), Some(220));
    assert_eq!(run.get("elapsed").and_then(JsonValue::as_u64), Some(225));
    assert_eq!(json.get("p95").and_then(JsonValue::as_u64), Some(225));
}

#[test]
fn adr0030_i4_budgets_table_and_measurement_scripts_contract() {
    let root = repo_root();
    let budgets = fs::read_to_string(root.join("docs/budgets.md")).expect("read docs/budgets.md");
    assert!(
        budgets.contains("| 名前 | 指標と単位 | 比較 | 値 | 計測のコマンド | ADR |"),
        "docs/budgets.md must use standard 6-column header"
    );
    for expected_row in [
        "LSP didChange 応答時間",
        "LSP semanticTokens/full 応答時間",
        "LSP hover 応答時間",
        "LSP completion 応答時間",
        "sh scripts/bench/lsp-budget.sh didChange",
        "sh scripts/bench/lsp-budget.sh semanticTokens",
        "sh scripts/bench/lsp-budget.sh hover",
        "sh scripts/bench/lsp-budget.sh completion",
        "プルリクエスト CI 所要時間",
        "sh scripts/ci/ci-latency.sh p95",
        "ADR 0030 A1",
        "ADR 0030 A2",
    ] {
        assert!(
            budgets.contains(expected_row),
            "docs/budgets.md missing `{expected_row}`"
        );
    }

    // lsp-budget.sh must reject missing, unknown, and extra arguments.
    let lsp_script = root.join("scripts/bench/lsp-budget.sh");
    for bad_args in [vec![], vec!["unknown"], vec!["hover", "extra"]] {
        let out = Command::new("sh")
            .arg(&lsp_script)
            .args(&bad_args)
            .current_dir(&root)
            .output()
            .expect("run lsp-budget.sh with bad args");
        assert!(
            !out.status.success(),
            "lsp-budget.sh must reject {bad_args:?}"
        );
    }

    // ci-latency.sh contract checks.
    let ci_script = root.join("scripts/ci/ci-latency.sh");
    assert!(ci_script.is_file(), "scripts/ci/ci-latency.sh must exist");

    // 1. Unset EMET_CI_LATENCY_RECORDS -> non-zero
    let out_unset = Command::new("sh")
        .arg(&ci_script)
        .arg("p95")
        .env_remove("EMET_CI_LATENCY_RECORDS")
        .current_dir(&root)
        .output()
        .expect("ci-latency.sh p95 unset");
    assert!(!out_unset.status.success());

    let tmp = TempDir::new("ci-latency");
    // 2. count: 0 -> non-zero
    let zero_path = tmp.path.join("zero.json");
    fs::write(&zero_path, r#"{"count":0,"p95":null,"runs":[]}"#).unwrap();
    let out_zero = Command::new("sh")
        .arg(&ci_script)
        .arg("p95")
        .env("EMET_CI_LATENCY_RECORDS", &zero_path)
        .current_dir(&root)
        .output()
        .expect("ci-latency.sh p95 zero");
    assert!(!out_zero.status.success());

    // 3. malformed JSON -> non-zero
    let bad_path = tmp.path.join("bad.json");
    fs::write(&bad_path, "{not-json").unwrap();
    let out_bad = Command::new("sh")
        .arg(&ci_script)
        .arg("p95")
        .env("EMET_CI_LATENCY_RECORDS", &bad_path)
        .current_dir(&root)
        .output()
        .expect("ci-latency.sh p95 malformed");
    assert!(!out_bad.status.success());

    // 4. valid 20-record file -> exit 0 and p95 on last line
    let ok_path = tmp.path.join("ok.json");
    fs::write(&ok_path, r#"{"count":20,"p95":275,"runs":[]}"#).unwrap();
    let out_ok = Command::new("sh")
        .arg(&ci_script)
        .arg("p95")
        .env("EMET_CI_LATENCY_RECORDS", &ok_path)
        .current_dir(&root)
        .output()
        .expect("ci-latency.sh p95 valid");
    assert!(
        out_ok.status.success(),
        "ci-latency.sh p95 valid failed: {}",
        String::from_utf8_lossy(&out_ok.stderr)
    );
    let stdout_ok = String::from_utf8_lossy(&out_ok.stdout);
    let last_ok = stdout_ok
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .expect("stdout line");
    assert_eq!(last_ok.trim(), "275");

    // 5. summary subcommand
    let sum_path = tmp.path.join("sum.json");
    fs::write(
        &sum_path,
        r#"{"count":20,"missing":0,"p95":275,"runs":[{"id":1,"elapsed":275,"job":"rust-test","execution":200}]}"#,
    )
    .unwrap();
    let out_sum = Command::new("sh")
        .arg(&ci_script)
        .arg("summary")
        .arg(&sum_path)
        .current_dir(&root)
        .output()
        .expect("ci-latency.sh summary");
    assert!(out_sum.status.success());
    assert!(String::from_utf8_lossy(&out_sum.stdout).contains("275"));

    // 5b. records aggregation excludes docs_only skipped runs and uses ceil(0.95*N)
    let mut attempts_json = String::from("[");
    for i in 1..=20 {
        if i > 1 {
            attempts_json.push(',');
        }
        let rust_name = if i == 19 { "rust" } else { "rust-test" };
        let end_sec = if i == 19 {
            "2026-12-09T00:04:40Z" // classify 10s + rust 270s = 280s
        } else if i == 20 {
            "2026-12-09T00:05:10Z" // classify 10s + rust-test 300s = 310s
        } else {
            "2026-12-09T00:04:10Z" // classify 10s + rust-test 240s = 250s
        };
        attempts_json.push_str(&format!(
            r#"{{"id":{i},"created_at":"2026-12-09T00:00:{i:02}Z","conclusion":"success","jobs":[{{"name":"classify","conclusion":"success","started_at":"2026-12-09T00:00:00Z","completed_at":"2026-12-09T00:00:10Z"}},{{"name":"{rust_name}","conclusion":"success","started_at":"2026-12-09T00:00:10Z","completed_at":"{end_sec}"}}]}}"#
        ));
    }
    attempts_json.push_str(
        r#",{"id":21,"created_at":"2026-12-09T00:00:59Z","conclusion":"success","jobs":[{"name":"classify","conclusion":"success","started_at":"2026-12-09T00:00:00Z","completed_at":"2026-12-09T00:00:10Z"},{"name":"rust-test","conclusion":"skipped","started_at":"2026-12-09T00:00:10Z","completed_at":"2026-12-09T00:00:10Z"}]}]"#,
    );
    let attempts_path = tmp.path.join("attempts.json");
    fs::write(&attempts_path, &attempts_json).unwrap();
    let out_rec = Command::new("sh")
        .arg(&ci_script)
        .arg("records")
        .arg(&attempts_path)
        .current_dir(&root)
        .output()
        .expect("ci-latency.sh records");
    assert!(
        out_rec.status.success(),
        "ci-latency.sh records failed: {}",
        String::from_utf8_lossy(&out_rec.stderr)
    );
    let rec_val = parse_json(&String::from_utf8_lossy(&out_rec.stdout)).expect("records JSON");
    assert_eq!(rec_val.get("count").and_then(JsonValue::as_u64), Some(20));
    assert_eq!(rec_val.get("p95").and_then(JsonValue::as_u64), Some(280));
}

#[test]
fn adr0030_a1_lsp_cache_typeenv_and_tests_adr0021_preserved() {
    // 1. ScopeIndex binary search lookups (`ref_at_offset`, `binder_at_offset`) including nested spans.
    let src = "\
calc :: Int -> Int -> Int
calc x y = let_val + y
  where {
    let_val = x + 1
  }
";
    let mut bag = DiagnosticBag::new();
    let module = parse_module("scope_idx.emet", src, &mut bag).expect("parse");
    let scope = resolve_module_scope(
        &ModuleId::root(PackageOrigin::Current),
        Some(src),
        &module,
        &BTreeMap::new(),
    );
    for r in &scope.refs {
        let hit = scope.ref_at_offset(r.span.start).expect("ref hit at start");
        assert_eq!(hit.span, r.span);
    }
    assert!(scope.ref_at_offset(0).is_none());
    assert!(scope.ref_at_offset(src.len() + 10).is_none());

    for b in &scope.binders {
        if b.span.start < b.span.end {
            let hit = scope
                .binder_at_offset(b.span.start)
                .expect("binder hit at start");
            // Smallest span containing `b.span.start` must have length <= `b.span`.
            assert!(
                hit.span.end.saturating_sub(hit.span.start)
                    <= b.span.end.saturating_sub(b.span.start)
            );
        }
    }

    // 2. Repeated incremental edits preserve hover, semanticTokens, and diagnostics.
    let fixture =
        fs::read_to_string(repo_root().join("tests/fixtures/lsp_bench_202.emet")).expect("fixture");
    let mut lsp = LspServer::new();
    let uri = "file:///bench.emet";
    lsp.handle_message(&did_open(uri, 1, &fixture));
    let updated = fixture.replace("fn100 x = fn099 x + 1", "fn100 x = fn099 x + 2");
    let notifs = lsp.handle_message(&did_change_full(uri, 2, &updated));
    assert_eq!(notifs.len(), 1);
    let hover = lsp.handle_message(&rpc_req(
        10,
        "textDocument/hover",
        JsonValue::Object(vec![
            ("textDocument".into(), td_id(uri)),
            ("position".into(), pos_json(201, 10)),
        ]),
    ));
    let hover_val = hover[0]
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(|c| c.get("value"))
        .and_then(JsonValue::as_str)
        .expect("hover on fn099");
    assert!(hover_val.contains("Int -> Int"), "got {hover_val}");

    // 3. Span::from_source line/column on multiline UTF-8 text.
    let s = "αβ\nγδ\n";
    let sp = Span::from_source("u.emet", s, s.find('δ').unwrap(), s.len());
    assert_eq!((sp.line, sp.column), (2, 2));
}

#[test]
fn adr0030_a2_budget_ci_workflow_split_permissions_and_dotfiles_pinned() {
    let root = repo_root();
    let yml = fs::read_to_string(root.join(".github/workflows/budget-ci.yml"))
        .expect("read .github/workflows/budget-ci.yml");

    assert!(yml.contains("workflow_run:"));
    assert!(yml.contains("workflows: [CI]"));
    assert!(yml.contains("workflow_dispatch:"));
    assert!(yml.contains("permissions: {}"));
    assert!(yml.contains("collect:"));
    assert!(yml.contains("measure:"));
    assert!(yml.contains("report:"));
    assert!(yml.contains("2bc52d88df74860db527b4cfb72a0356d15704e6"));
    assert!(yml.contains("tett23/dotfiles"));
    assert!(yml.contains("actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9"));
    assert!(yml.contains("actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333"));
    assert!(yml.contains("persist-credentials: false"));
    assert!(yml.contains("issues: write"));
    assert!(yml.contains("actions: read"));
    assert!(yml.contains("--measure-to"));
    assert!(yml.contains("--report-from"));

    // Security isolation: `report` job must not checkout the target repository (only dotfiles).
    let report_section = yml.split("\n  report:").nth(1).expect("report job section");
    assert!(
        report_section.contains("repository: tett23/dotfiles"),
        "report job must checkout tett23/dotfiles"
    );
    assert_eq!(
        report_section.matches("uses: actions/checkout@").count(),
        1,
        "report job must only checkout tett23/dotfiles, not the target repository"
    );

    // `measure` job must NOT receive issues: write or GH_TOKEN.
    let measure_section = yml
        .split("\n  measure:")
        .nth(1)
        .and_then(|s| s.split("\n  report:").next())
        .expect("measure job section");
    assert!(!measure_section.contains("issues: write"));
    assert!(!measure_section.contains("GH_TOKEN"));

    assert_all_uses_pinned_to_40_hex(&yml, "budget-ci.yml");
}

#[test]
fn adr0030_a3_docs_budgets_specs_readme_and_roadmap_synced() {
    let root = repo_root();
    let budgets = fs::read_to_string(root.join("docs/budgets.md")).expect("docs/budgets.md");
    let specs =
        fs::read_to_string(root.join("docs/specifications.md")).expect("docs/specifications.md");
    let roadmap = fs::read_to_string(root.join("docs/roadmap.md")).expect("docs/roadmap.md");
    let readme_en = fs::read_to_string(root.join("README.md")).expect("README.md");
    let readme_ja = fs::read_to_string(root.join("README.ja.md")).expect("README.ja.md");
    let adr0030 = fs::read_to_string(root.join("docs/adr/0030-lsp-and-ci-performance-budgets.md"))
        .expect("ADR 0030");

    assert!(budgets.contains("ADR 0030"));
    assert!(
        specs.contains("adr/0030-lsp-and-ci-performance-budgets.md"),
        "docs/specifications.md must link to ADR 0030"
    );
    assert!(
        specs.contains("budgets.md"),
        "docs/specifications.md must reference docs/budgets.md"
    );
    assert!(
        readme_en.contains("docs/budgets.md") && readme_en.contains("budget-ci.yml"),
        "README.md must reference docs/budgets.md and budget-ci.yml"
    );
    assert!(
        readme_ja.contains("docs/budgets.md") && readme_ja.contains("budget-ci.yml"),
        "README.ja.md must reference docs/budgets.md and budget-ci.yml"
    );
    assert!(
        !roadmap.contains(
            "LSP 応答予算（16 ms）および PR CI 予算（300 s）の導入と非破壊高速化（未実装）"
        ),
        "docs/roadmap.md must not retain unimplemented marker for completed ADR 0030"
    );
    assert!(
        adr0030.lines().any(|line| {
            line == "Status: accepted"
                || line == r#"Status: superseded [{"part":"PR CI のキャッシュと並列分割による非破壊高速化","by":["docs/adr/0053-split-pr-ci-rust-jobs.md"]}]"#
        }),
        "ADR 0030 status must be valid"
    );
    let _ = parse_json;
    let _ = ByteRange::new(0, 0);
}

fn assert_all_uses_pinned_to_40_hex(yml: &str, label: &str) {
    for (idx, line) in yml.lines().enumerate() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("uses:")
            .or_else(|| trimmed.strip_prefix("- uses:"))
        else {
            continue;
        };
        let target = rest.split('#').next().unwrap_or("").trim();
        let (_, sha) = target
            .split_once('@')
            .unwrap_or_else(|| panic!("{label}:{}: missing `@` in `{target}`", idx + 1));
        assert_eq!(
            sha.len(),
            40,
            "{label}:{}: action ref `{target}` is not a 40-char SHA",
            idx + 1
        );
        assert!(
            sha.chars().all(|c| c.is_ascii_hexdigit()),
            "{label}:{}: action ref `{target}` has non-hex chars",
            idx + 1
        );
    }
}
