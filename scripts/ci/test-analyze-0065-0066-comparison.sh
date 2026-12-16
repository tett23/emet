#!/bin/sh
# Test scripts/ci/analyze-0065-0066-comparison.sh with offline mock fixtures.
set -eu

cd "$(dirname "$0")/../.."

tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-test-cmp-0065.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

make_job() {
    id=$1
    name=$2
    conclusion=$3
    start=$4
    end=$5
    steps=${6:-"[]"}
    jq -n \
        --argjson id "$id" \
        --arg name "$name" \
        --arg conclusion "$conclusion" \
        --arg start "$start" \
        --arg end "$end" \
        --argjson steps "$steps" \
        '{id: $id, name: $name, conclusion: $conclusion, started_at: $start, completed_at: $end, steps: $steps}'
}

# Run 1001: valid pair (classify=5s, base slowest=rust-musl 200s -> CP=205s, cand slowest=rust-test 150s -> CP=155s)
jq -s '{jobs: .}' > "$tmp/run_1001_jobs.json" <<EOF_JOBS
$(make_job 101 "classify" "success" "2026-12-16T00:00:00Z" "2026-12-16T00:00:05Z")
$(make_job 102 "baseline / rust-lint" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:01:10Z")
$(make_job 103 "baseline / rust-test" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:40Z")
$(make_job 104 "baseline / rust-integration (0)" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:20Z")
$(make_job 105 "baseline / rust-integration (1)" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:03:00Z")
$(make_job 106 "baseline / rust-wasi-core" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:01:30Z")
$(make_job 107 "baseline / rust-wasi-regressions" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:03:10Z")
$(make_job 108 "baseline / rust-lsp-budget" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:00Z")
$(make_job 109 "baseline / rust-musl" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:03:30Z" '[{"name":"Cache static musl target (comparison)","started_at":"2026-12-16T00:00:12Z","completed_at":"2026-12-16T00:00:25Z"},{"name":"Post Cache static musl target (comparison)","started_at":"2026-12-16T00:03:18Z","completed_at":"2026-12-16T00:03:29Z"}]')
$(make_job 110 "candidate / rust-lint" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:01:10Z")
$(make_job 111 "candidate / rust-test" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:40Z")
$(make_job 112 "candidate / rust-integration (0)" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:35Z")
$(make_job 113 "candidate / rust-integration (1)" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:38Z")
$(make_job 114 "candidate / rust-wasi-core" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:01:30Z")
$(make_job 115 "candidate / rust-wasi-regressions" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:10Z")
$(make_job 116 "candidate / rust-lsp-budget" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:02:00Z")
$(make_job 117 "candidate / rust-musl" "success" "2026-12-16T00:00:10Z" "2026-12-16T00:01:50Z" '[{"name":"Restore static musl cache (comparison)","started_at":"2026-12-16T00:00:12Z","completed_at":"2026-12-16T00:00:22Z"}]')
$(make_job 118 "candidate / rust-musl" "skipped" "2026-12-16T00:00:10Z" "2026-12-16T00:00:10Z")
EOF_JOBS

cat <<'EOF_LOG' > "$tmp/job_109.log"
2026-12-16T00:00:40.0000000Z     Finished `dev` profile [unoptimized + debuginfo] target(s) in 20.50s
2026-12-16T00:02:30.0000000Z     Finished `test` profile [optimized + debuginfo] target(s) in 1m 53s
2026-12-16T00:02:31.0000000Z test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.45s
EOF_LOG

cat <<'EOF_LOG' > "$tmp/job_115.log"
2026-12-16T00:01:00.0000000Z     Finished `dev` profile [unoptimized + debuginfo] target(s) in 25.00s
2026-12-16T00:01:01.0000000Z      Running tests/adr0038.rs (target/debug/deps/adr0038-123)
2026-12-16T00:01:28.0000000Z test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 26.43s
2026-12-16T00:01:29.0000000Z      Running tests/adr0039.rs (target/debug/deps/adr0039-456)
2026-12-16T00:01:49.0000000Z test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 19.57s
EOF_LOG

# Run 1002: failed candidate job -> must be excluded with reason
jq -s '{jobs: .}' > "$tmp/run_1002_jobs.json" <<EOF_JOBS
$(make_job 201 "classify" "success" "2026-12-16T01:00:00Z" "2026-12-16T01:00:04Z")
$(make_job 202 "candidate / rust-test" "failure" "2026-12-16T01:00:05Z" "2026-12-16T01:01:00Z")
EOF_JOBS

out=$(sh scripts/ci/analyze-0065-0066-comparison.sh --from-dir "$tmp" 1001 1002)
printf '%s\n' "$out"

printf '%s\n' "$out" | grep -qF -- "- Valid pairs: 1 (A3 requires >= 10)"
printf '%s\n' "$out" | grep -qF -- "- Excluded runs: 1"
printf '%s\n' "$out" | grep -qF -- "| 1002 |"
printf '%s\n' "$out" | grep -qF -- "| 1001 | 5 | 205 | rust-musl (200s) | 155 | rust-test (150s) | 170 | 148 |"
printf '%s\n' "$out" | grep -qF -- "| 1001 | baseline | rust-musl | 13 | 11 | 133.50 | 0.45 | - | - |"
printf '%s\n' "$out" | grep -qF -- "| 1001 | candidate | rust-wasi-regressions | 0 | 0 | 25.00 | 46.00 | 26.43 | 19.57 |"
printf '%s\n' "$out" | grep -qF -- "| 1001 | candidate | rust-musl | 10 | 0 | 0.00 | 0.00 | - | - |"
