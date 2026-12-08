use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const EXPECTED_TLA2TOOLS_SHA256: &str =
    "28db9aefb82351b746c3d87cfab58a9c82ae704ebcc9ee7544b79e68462d6f1b";
const EXPECTED_LEAN_LINUX_SHA256: &str =
    "6d7e1c6f951009b7f277df996c196c9747c0b6b80b30b74e61acc894577a3106";

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn read_workflow() -> String {
    let path = repo_root().join(".github/workflows/formal.yml");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn extract_top_level_section(yaml: &str, key: &str) -> String {
    let target = format!("{key}:");
    let mut in_section = false;
    let mut lines = Vec::new();
    for line in yaml.lines() {
        let is_top_level = !line.is_empty()
            && !line.starts_with(' ')
            && !line.starts_with('\t')
            && !line.starts_with('#');
        if is_top_level {
            if line.trim_end() == target || line.starts_with(&format!("{target} ")) {
                in_section = true;
                lines.push(line);
                continue;
            }
            if in_section {
                break;
            }
        }
        if in_section {
            lines.push(line);
        }
    }
    lines.join("\n")
}

fn extract_job_section(yaml: &str, job_name: &str) -> String {
    let jobs = extract_top_level_section(yaml, "jobs");
    let target = format!("  {job_name}:");
    let mut in_job = false;
    let mut lines = Vec::new();
    for line in jobs.lines() {
        let is_job_header = line.starts_with("  ")
            && !line.starts_with("   ")
            && !line.trim_start().starts_with('#')
            && line.trim_end().ends_with(':');
        if is_job_header {
            if line.trim_end() == target {
                in_job = true;
                lines.push(line);
                continue;
            }
            if in_job {
                break;
            }
        }
        if in_job {
            lines.push(line);
        }
    }
    lines.join("\n")
}

fn extract_report_failure_run_script(yaml: &str) -> String {
    let job = extract_job_section(yaml, "report-failure");
    let mut lines = job.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(pos) = line.find("run: |") {
            let base_indent = line[..pos].len() + 2;
            let mut script_lines = Vec::new();
            for body_line in lines {
                if body_line.trim().is_empty() {
                    script_lines.push("");
                    continue;
                }
                let indent = body_line.len() - body_line.trim_start_matches(' ').len();
                if indent < base_indent {
                    break;
                }
                script_lines.push(&body_line[base_indent..]);
            }
            return script_lines.join("\n");
        }
    }
    panic!("report-failure job must contain a `run: |` block");
}

fn contains_identifier(src: &str, ident: &str) -> bool {
    let bytes = src.as_bytes();
    let needle = ident.as_bytes();
    let mut idx = 0;
    while let Some(found) = src[idx..].find(ident) {
        let start = idx + found;
        let end = start + needle.len();
        let left_ok =
            start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let right_ok =
            end == bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if left_ok && right_ok {
            return true;
        }
        idx = start + 1;
    }
    false
}

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let dir = env::temp_dir().join(format!("emet-{label}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn adr0015_i1_formal_workflow_triggers_only_pr_schedule_and_dispatch() {
    let yaml = read_workflow();
    let on_block = extract_top_level_section(&yaml, "on");
    assert!(!on_block.is_empty(), "`on:` section missing in formal.yml");
    assert!(
        on_block.contains("pull_request:"),
        "missing pull_request trigger"
    );
    assert!(on_block.contains("schedule:"), "missing schedule trigger");
    assert!(
        on_block.contains("0 18 * * *"),
        "schedule cron must be `0 18 * * *` (JST 03:00)"
    );
    assert!(
        on_block.contains("workflow_dispatch:"),
        "missing workflow_dispatch trigger"
    );
    assert!(
        !on_block
            .lines()
            .any(|l| l.trim_start().starts_with("push:")),
        "formal.yml must not trigger on `push`"
    );
}

#[test]
fn adr0015_i2_pr_and_nightly_run_lean_sorry_check_and_all_tlc_models() {
    let yaml = read_workflow();

    let classify_job = extract_job_section(&yaml, "classify");
    assert!(
        classify_job.contains("scripts/ci/classify-changes.sh"),
        "classify job must invoke scripts/ci/classify-changes.sh"
    );
    assert!(
        classify_job.contains("docs_only:"),
        "classify job must expose docs_only output"
    );

    for job_name in ["lean", "tlc"] {
        let job = extract_job_section(&yaml, job_name);
        assert!(
            job.contains("needs: classify"),
            "{job_name} job must depend on classify"
        );
        assert!(
            job.contains("github.event_name != 'pull_request'")
                && job.contains("needs.classify.outputs.docs_only != 'true'"),
            "{job_name} job must skip only on docs-only pull_request"
        );
    }

    let lean_job = extract_job_section(&yaml, "lean");
    assert!(
        lean_job.contains("sorry"),
        "lean job must guard against sorry"
    );
    assert!(
        lean_job.contains("admit"),
        "lean job must guard against admit"
    );
    assert!(
        lean_job.contains("formal/*.lean"),
        "lean job must check all formal/*.lean files"
    );

    let tlc_job = extract_job_section(&yaml, "tlc");
    assert!(
        tlc_job.contains("formal/*.tla"),
        "tlc job must iterate all formal/*.tla models"
    );
    assert!(
        tlc_job.contains(".cfg"),
        "tlc job must require matching .cfg for every .tla"
    );
    assert!(
        tlc_job.contains("tlc2.TLC -workers auto -cleanup"),
        "tlc job must run `tlc2.TLC -workers auto -cleanup`"
    );
}

#[test]
fn adr0015_i3_nightly_failure_issue_checks_duplicates_and_comments() {
    let yaml = read_workflow();
    let top_perms = extract_top_level_section(&yaml, "permissions");
    assert!(
        top_perms.contains("contents: read"),
        "workflow permissions must specify contents: read"
    );
    assert!(
        !top_perms.contains("issues: write"),
        "workflow-level permissions must not grant issues: write"
    );

    let report_job = extract_job_section(&yaml, "report-failure");
    assert!(
        report_job.contains("needs: [lean, tlc]"),
        "report-failure must depend on lean and tlc"
    );
    assert!(
        report_job.contains("if: failure() && github.event_name == 'schedule'"),
        "report-failure must trigger only on failure during schedule"
    );
    assert!(
        report_job.contains("contents: read") && report_job.contains("issues: write"),
        "report-failure must grant contents: read and issues: write"
    );
    assert!(
        report_job.contains("gh issue list") && report_job.contains("formal-verification-failure"),
        "report-failure must search open formal-verification-failure issues"
    );
    assert!(
        report_job.contains("gh issue comment"),
        "report-failure must comment on existing open issue"
    );
    assert!(
        report_job.contains("gh issue create"),
        "report-failure must create an issue when none exists"
    );
}

#[test]
fn adr0015_i4_external_action_shas_and_tool_sha256_digests_are_pinned() {
    let yaml = read_workflow();
    let uses_lines: Vec<&str> = yaml
        .lines()
        .filter(|l| l.trim_start().starts_with("uses:") || l.trim_start().starts_with("- uses:"))
        .collect();
    assert!(
        !uses_lines.is_empty(),
        "workflow must declare external actions"
    );
    for line in uses_lines {
        let spec = line
            .split("uses:")
            .nth(1)
            .unwrap()
            .split('#')
            .next()
            .unwrap()
            .trim();
        let (_, rev) = spec
            .split_once('@')
            .unwrap_or_else(|| panic!("action missing @sha: {spec}"));
        assert_eq!(
            rev.len(),
            40,
            "action `{spec}` must be pinned to a 40-char commit SHA"
        );
        assert!(
            rev.chars().all(|c| c.is_ascii_hexdigit()),
            "action `{spec}` commit SHA must be hex"
        );
    }

    assert!(
        yaml.contains("https://github.com/tlaplus/tlaplus/releases/download/v1.8.0/tla2tools.jar"),
        "tla2tools.jar v1.8.0 release URL must be pinned"
    );
    assert!(
        yaml.contains(EXPECTED_TLA2TOOLS_SHA256),
        "tla2tools.jar SHA-256 digest must be pinned"
    );
    assert!(
        yaml.contains(
            "https://github.com/leanprover/lean4/releases/download/v4.7.0/lean-4.7.0-linux.tar.zst"
        ),
        "lean-4.7.0-linux.tar.zst release URL must be pinned"
    );
    assert!(
        yaml.contains(EXPECTED_LEAN_LINUX_SHA256),
        "lean-4.7.0-linux.tar.zst SHA-256 digest must be pinned"
    );
    assert_eq!(
        yaml.matches("sha256sum -c").count(),
        2,
        "both Lean and tla2tools downloads must verify via `sha256sum -c`"
    );
}

#[test]
fn adr0015_a1_formal_workflow_lean_toolchain_and_test_scheduler_cfg_align() {
    let root = repo_root();
    let toolchain = fs::read_to_string(root.join("lean-toolchain"))
        .expect("lean-toolchain must exist at repo root");
    assert_eq!(toolchain.trim(), "leanprover/lean4:v4.7.0");

    let cfg = fs::read_to_string(root.join("formal/TestScheduler.cfg"))
        .expect("formal/TestScheduler.cfg must exist");
    assert!(cfg.contains("SPECIFICATION Spec"));
    assert!(cfg.contains("INVARIANT TypeInvariant"));
    assert!(cfg.contains("INVARIANT NoLostTests"));
    assert!(cfg.contains("INVARIANT DeterministicResults"));

    for entry in fs::read_dir(root.join("formal")).expect("read formal/") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) == Some("tla") {
            let cfg_path = path.with_extension("cfg");
            assert!(
                cfg_path.is_file(),
                "missing matching .cfg for {}",
                path.display()
            );
        }
    }

    let yaml = read_workflow();
    assert!(yaml.contains("lean-toolchain"));
    assert!(yaml.contains("v4.7.0"));
}

#[test]
fn adr0015_a2_local_lean_checks_all_files_and_tlc_models_pass() {
    let root = repo_root();
    let mut lean_files = Vec::new();
    let mut tla_files = Vec::new();
    for entry in fs::read_dir(root.join("formal")).expect("read formal/") {
        let path = entry.expect("dir entry").path();
        match path.extension().and_then(|s| s.to_str()) {
            Some("lean") => lean_files.push(path),
            Some("tla") => tla_files.push(path),
            _ => {}
        }
    }
    assert!(!lean_files.is_empty(), "formal/ must contain .lean files");
    assert!(!tla_files.is_empty(), "formal/ must contain .tla files");

    for path in &lean_files {
        let src = fs::read_to_string(path).expect("read lean file");
        assert!(
            !contains_identifier(&src, "sorry"),
            "{} must not contain sorry",
            path.display()
        );
        assert!(
            !contains_identifier(&src, "admit"),
            "{} must not contain admit",
            path.display()
        );
    }

    if let Ok(ver) = Command::new("lean").arg("--version").output()
        && ver.status.success()
    {
        for path in &lean_files {
            let out = Command::new("lean")
                .arg(path)
                .output()
                .expect("execute lean");
            assert!(
                out.status.success(),
                "lean failed for {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    for tla in &tla_files {
        let tla_src = fs::read_to_string(tla).expect("read tla file");
        let cfg_path = tla.with_extension("cfg");
        let cfg_src = fs::read_to_string(&cfg_path).expect("read matching cfg");
        for inv in cfg_src
            .lines()
            .filter_map(|l| l.trim().strip_prefix("INVARIANT "))
        {
            assert!(
                tla_src.contains(inv.trim()),
                "{} must define invariant `{}` referenced by {}",
                tla.display(),
                inv.trim(),
                cfg_path.display()
            );
        }
    }

    let jar = env::var_os("TLA2TOOLS_JAR")
        .map(PathBuf::from)
        .filter(|p| p.is_file());
    if let Some(jar_path) = jar
        && let Ok(jver) = Command::new("java").arg("-version").output()
        && jver.status.success()
    {
        let meta = unique_temp_dir("tlc-meta");
        for tla in &tla_files {
            let cfg = tla.with_extension("cfg");
            let out = Command::new("java")
                .arg("-cp")
                .arg(&jar_path)
                .arg("tlc2.TLC")
                .arg("-workers")
                .arg("auto")
                .arg("-cleanup")
                .arg("-metadir")
                .arg(&meta)
                .arg("-config")
                .arg(&cfg)
                .arg(tla)
                .output()
                .expect("execute tlc2.TLC");
            assert!(
                out.status.success(),
                "TLC failed for {}: {}",
                tla.display(),
                String::from_utf8_lossy(&out.stdout)
            );
        }
        let _ = fs::remove_dir_all(&meta);
    }
}

#[test]
fn adr0015_a3_issue_dedup_branch_and_docs_only_skip_classification() {
    let root = repo_root();
    let classify_script = root.join("scripts/ci/classify-changes.sh");

    let git_dir = unique_temp_dir("adr0015-classify");
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&git_dir)
            .args(args)
            .output()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run_git(&["init", "-q", "-b", "main"]);
    run_git(&["config", "user.name", "emet test"]);
    run_git(&["config", "user.email", "test@example.invalid"]);
    run_git(&["config", "commit.gpgsign", "false"]);
    run_git(&["config", "core.hooksPath", "/dev/null"]);

    fs::create_dir_all(git_dir.join("docs")).unwrap();
    fs::create_dir_all(git_dir.join("formal")).unwrap();
    fs::create_dir_all(git_dir.join(".github/workflows")).unwrap();
    fs::write(git_dir.join("docs/specifications.md"), "init\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-qm", "init"]);

    fs::write(git_dir.join("docs/specifications.md"), "updated\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-qm", "docs update"]);
    let docs_out = Command::new("bash")
        .current_dir(&git_dir)
        .arg(&classify_script)
        .args(["HEAD^", "HEAD"])
        .output()
        .expect("run classify-changes.sh");
    assert!(docs_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&docs_out.stdout).trim(),
        "docs_only=true"
    );

    fs::write(git_dir.join("formal/Termination.lean"), "-- changed\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-qm", "formal update"]);
    let formal_out = Command::new("bash")
        .current_dir(&git_dir)
        .arg(&classify_script)
        .args(["HEAD^", "HEAD"])
        .output()
        .expect("run classify-changes.sh");
    assert!(formal_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&formal_out.stdout).trim(),
        "docs_only=false"
    );

    fs::write(
        git_dir.join(".github/workflows/formal.yml"),
        "name: Formal\n",
    )
    .unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-qm", "workflow update"]);
    let wf_out = Command::new("bash")
        .current_dir(&git_dir)
        .arg(&classify_script)
        .args(["HEAD^", "HEAD"])
        .output()
        .expect("run classify-changes.sh");
    assert!(wf_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&wf_out.stdout).trim(),
        "docs_only=false"
    );
    let _ = fs::remove_dir_all(&git_dir);

    let yaml = read_workflow();
    let report_script = extract_report_failure_run_script(&yaml);
    let mock_dir = unique_temp_dir("adr0015-mock-gh");
    let bin_dir = mock_dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let mock_gh = bin_dir.join("gh");
    fs::write(
        &mock_gh,
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$MOCK_GH_LOG"
if [ "$1" = "issue" ] && [ "$2" = "list" ]; then
  printf '%s' "${MOCK_EXISTING_ISSUE:-}"
fi
exit 0
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&mock_gh).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&mock_gh, perms).unwrap();

    let path_env = format!(
        "{}:{}",
        bin_dir.display(),
        env::var("PATH").unwrap_or_default()
    );

    let log_new = mock_dir.join("new.log");
    let out_new = Command::new("sh")
        .args(["-eu", "-c", &report_script])
        .env("PATH", &path_env)
        .env("MOCK_GH_LOG", &log_new)
        .env("MOCK_EXISTING_ISSUE", "")
        .env("GH_TOKEN", "dummy")
        .env("GITHUB_REPOSITORY", "tett23/emet")
        .env("GITHUB_SERVER_URL", "https://github.com")
        .env("GITHUB_RUN_ID", "12345")
        .env("GITHUB_SHA", "deadbeef")
        .output()
        .expect("run report script (no existing issue)");
    assert!(
        out_new.status.success(),
        "report script failed: {}",
        String::from_utf8_lossy(&out_new.stderr)
    );
    let log_new_text = fs::read_to_string(&log_new).unwrap();
    assert!(log_new_text.contains("issue list"));
    assert!(log_new_text.contains("label create"));
    assert!(log_new_text.contains("issue create"));
    assert!(!log_new_text.contains("issue comment"));

    let log_dup = mock_dir.join("dup.log");
    let out_dup = Command::new("sh")
        .args(["-eu", "-c", &report_script])
        .env("PATH", &path_env)
        .env("MOCK_GH_LOG", &log_dup)
        .env("MOCK_EXISTING_ISSUE", "42")
        .env("GH_TOKEN", "dummy")
        .env("GITHUB_REPOSITORY", "tett23/emet")
        .env("GITHUB_SERVER_URL", "https://github.com")
        .env("GITHUB_RUN_ID", "12345")
        .env("GITHUB_SHA", "deadbeef")
        .output()
        .expect("run report script (existing issue)");
    assert!(
        out_dup.status.success(),
        "report script failed: {}",
        String::from_utf8_lossy(&out_dup.stderr)
    );
    let log_dup_text = fs::read_to_string(&log_dup).unwrap();
    assert!(log_dup_text.contains("issue list"));
    assert!(log_dup_text.contains("issue comment 42"));
    assert!(!log_dup_text.contains("issue create"));

    let _ = fs::remove_dir_all(&mock_dir);
}
