#!/bin/sh
# Analyze completed runs of .github/workflows/compare-0065-0066.yml (ADR 0065 A3..A6, ADR 0066 A3).
# Usage:
#   sh scripts/ci/analyze-0065-0066-comparison.sh [--repo OWNER/REPO] [--from-dir DIR] <run_id>...
set -eu

usage() {
    printf 'usage: %s [--repo OWNER/REPO] [--from-dir DIR] <run_id>...\n' "$0" >&2
    exit 2
}

repo=${GITHUB_REPOSITORY:-tett23/emet}
from_dir=

while [ "$#" -gt 0 ]; do
    case "$1" in
        --repo)
            [ "$#" -ge 2 ] || usage
            repo=$2
            shift 2
            ;;
        --from-dir)
            [ "$#" -ge 2 ] || usage
            from_dir=$2
            shift 2
            ;;
        -h | --help)
            usage
            ;;
        --)
            shift
            break
            ;;
        -*)
            usage
            ;;
        *)
            break
            ;;
    esac
done

[ "$#" -ge 1 ] || usage

tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-cmp-0065.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

fetch_jobs_json() {
    run_id=$1
    out=$2
    if [ -n "$from_dir" ]; then
        src="$from_dir/run_${run_id}_jobs.json"
        [ -f "$src" ] || {
            printf 'analyze-0065-0066: missing fixture %s\n' "$src" >&2
            return 1
        }
        cp "$src" "$out"
    else
        gh api --paginate "repos/$repo/actions/runs/$run_id/jobs?per_page=100" \
            | jq -s '{jobs: [.[].jobs[]]}' > "$out"
    fi
}

fetch_job_log() {
    job_id=$1
    out=$2
    if [ -n "$from_dir" ]; then
        src="$from_dir/job_${job_id}.log"
        if [ -f "$src" ]; then
            cp "$src" "$out"
        else
            : > "$out"
        fi
    else
        if ! gh api "repos/$repo/actions/jobs/$job_id/logs" > "$out" 2>/dev/null; then
            : > "$out"
        fi
    fi
}

parse_job_log() {
    log_file=$1
    LC_ALL=C awk '
        function to_sec(expr,    m_part, s_part) {
            if (match(expr, /([0-9]+)m[[:space:]]+([0-9]+(\.[0-9]+)?)s/)) {
                m_part = substr(expr, RSTART, RLENGTH)
                sub(/m.*/, "", m_part)
                s_part = substr(expr, RSTART, RLENGTH)
                sub(/^[0-9]+m[[:space:]]+/, "", s_part)
                sub(/s$/, "", s_part)
                return m_part * 60 + s_part
            }
            if (match(expr, /([0-9]+(\.[0-9]+)?)s/)) {
                s_part = substr(expr, RSTART, RLENGTH)
                sub(/s$/, "", s_part)
                return s_part + 0
            }
            return 0
        }
        BEGIN {
            build_sec = 0
            test_sec = 0
            adr0038 = ""
            adr0039 = ""
            current_target = ""
        }
        {
            line = $0
            sub(/^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z[[:space:]]*/, "", line)
            if (line ~ /Finished .* target\(s\) in /) {
                rest = line
                sub(/.*Finished .* target\(s\) in /, "", rest)
                build_sec += to_sec(rest)
            }
            if (match(line, /Running (unittests )?tests\/(adr[0-9]+)\.rs/)) {
                seg = substr(line, RSTART, RLENGTH)
                sub(/.*tests\//, "", seg)
                sub(/\.rs$/, "", seg)
                current_target = seg
            } else if (line ~ /^[[:space:]]*Running /) {
                current_target = ""
            }
            if (line ~ /test result: .* finished in [0-9]+(\.[0-9]+)?s/) {
                rest = line
                sub(/.*finished in /, "", rest)
                t = to_sec(rest)
                test_sec += t
                if (current_target == "adr0038") {
                    adr0038 = sprintf("%.2f", (adr0038 == "" ? 0 : adr0038) + t)
                } else if (current_target == "adr0039") {
                    adr0039 = sprintf("%.2f", (adr0039 == "" ? 0 : adr0039) + t)
                }
            }
        }
        END {
            printf "%.2f\t%.2f\t%s\t%s\n", build_sec, test_sec, (adr0038 == "" ? "-" : adr0038), (adr0039 == "" ? "-" : adr0039)
        }
    ' "$log_file"
}

: > "$tmp/runs.jsonl"
: > "$tmp/excluded.tsv"
: > "$tmp/details.tsv"

for run_id in "$@"; do
    jobs_json="$tmp/run_${run_id}_jobs.json"
    if ! fetch_jobs_json "$run_id" "$jobs_json"; then
        printf '%s\tfailed to fetch jobs JSON\n' "$run_id" >> "$tmp/excluded.tsv"
        continue
    fi

    eval_json="$tmp/run_${run_id}_eval.json"
    jq -c --arg run_id "$run_id" '
      def ts:
        if type == "string" then try fromdateiso8601 catch null else null end;
      def sec:
        (.started_at | ts) as $s
        | (.completed_at | ts) as $e
        | if $s != null and $e != null and $e >= $s then ($e - $s) else null end;
      def step_sec(pred):
        [ (.steps // [])[]
          | select(pred)
          | sec
          | select(. != null)
        ] | add // 0;
      def required_jobs:
        [
          "rust-lint",
          "rust-test",
          "rust-integration (0)",
          "rust-integration (1)",
          "rust-wasi-core",
          "rust-wasi-regressions",
          "rust-lsp-budget",
          "rust-musl"
        ];
      def side_summary($prefix):
        [ .jobs[]
          | select(.conclusion != "skipped" and (.name | startswith($prefix)))
          | {
              id,
              short: (.name | sub("^" + $prefix; "")),
              conclusion,
              sec: sec,
              cache_restore: step_sec(
                ((.name | startswith("Post ")) | not)
                and (.name | test("Cache |Restore |actions/cache"))
              ),
              cache_save: step_sec(
                (.name | test("^Post (Cache |Restore |Run actions/cache)|^Save "))
              )
            }
        ] as $jobs
        | ($jobs | map({key: .short, value: .}) | from_entries) as $by_name
        | [ required_jobs[] as $req
            | if ($by_name[$req] == null) then "missing " + $prefix + $req
              elif ($by_name[$req].conclusion != "success") then $prefix + $req + " (" + ($by_name[$req].conclusion // "unknown") + ")"
              elif ($by_name[$req].sec == null) then $prefix + $req + " (missing timestamps)"
              else empty
              end
          ] as $errors
        | {
            ok: (($errors | length) == 0),
            errors: $errors,
            jobs: $by_name,
            slowest_job: (if ($jobs | length) > 0 and all($jobs[]; .sec != null) then ($jobs | max_by([.sec, .short])) else null end),
            slowest_integration: (
              if ($by_name["rust-integration (0)"].sec != null and $by_name["rust-integration (1)"].sec != null) then
                ([$by_name["rust-integration (0)"].sec, $by_name["rust-integration (1)"].sec] | max)
              else null end
            )
          };
      ([ .jobs[] | select(.name == "classify" and .conclusion != "skipped") ] | .[0]) as $classify
      | ($classify | if . == null then null else sec end) as $classify_sec
      | (if $classify == null then ["missing classify"]
         elif $classify.conclusion != "success" then ["classify (" + ($classify.conclusion // "unknown") + ")"]
         elif $classify_sec == null then ["classify (missing timestamps)"]
         else [] end) as $c_err
      | side_summary("baseline / ") as $base
      | side_summary("candidate / ") as $cand
      | ($c_err + $base.errors + $cand.errors) as $all_errors
      | {
          run_id: $run_id,
          valid: (($all_errors | length) == 0),
          reason: ($all_errors | join(", ")),
          classify_sec: $classify_sec,
          baseline: {
            critical_path: (if $classify_sec != null and $base.slowest_job != null then ($classify_sec + $base.slowest_job.sec) else null end),
            slowest_job: ($base.slowest_job.short // null),
            slowest_sec: ($base.slowest_job.sec // null),
            slowest_integration: $base.slowest_integration,
            jobs: $base.jobs
          },
          candidate: {
            critical_path: (if $classify_sec != null and $cand.slowest_job != null then ($classify_sec + $cand.slowest_job.sec) else null end),
            slowest_job: ($cand.slowest_job.short // null),
            slowest_sec: ($cand.slowest_job.sec // null),
            slowest_integration: $cand.slowest_integration,
            jobs: $cand.jobs
          }
        }
    ' "$jobs_json" > "$eval_json"

    if ! jq -e '.valid' "$eval_json" > /dev/null; then
        reason=$(jq -r '.reason' "$eval_json")
        printf '%s\t%s\n' "$run_id" "$reason" >> "$tmp/excluded.tsv"
        continue
    fi

    cat "$eval_json" >> "$tmp/runs.jsonl"

    for side in baseline candidate; do
        for job_short in "rust-musl" "rust-wasi-regressions" "rust-integration (0)" "rust-integration (1)"; do
            job_id=$(jq -r --arg s "$side" --arg j "$job_short" '.[$s].jobs[$j].id' "$eval_json")
            restore_sec=$(jq -r --arg s "$side" --arg j "$job_short" '.[$s].jobs[$j].cache_restore' "$eval_json")
            save_sec=$(jq -r --arg s "$side" --arg j "$job_short" '.[$s].jobs[$j].cache_save' "$eval_json")
            log_file="$tmp/job_${job_id}.log"
            fetch_job_log "$job_id" "$log_file"
            metrics=$(parse_job_log "$log_file")
            printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
                "$run_id" "$side" "$job_short" "$restore_sec" "$save_sec" "$metrics" >> "$tmp/details.tsv"
        done
    done
done

jq -s '.' "$tmp/runs.jsonl" > "$tmp/valid_runs.json"

jq -r --rawfile excluded "$tmp/excluded.tsv" '
  def p50($arr):
    ($arr | sort) as $s
    | ($s | length) as $n
    | if $n == 0 then null else $s[((($n + 1) / 2) | floor) - 1] end;
  def maxv($arr):
    if ($arr | length) == 0 then null else ($arr | max) end;
  def fmt_diff($a; $b):
    if $a == null or $b == null then "-"
    else (($b - $a) | if . > 0 then "+\(.)" else "\(.)" end)
    end;
  . as $runs
  | ($runs | length) as $n
  | ([ $excluded | split("\n")[] | select(length > 0) ]) as $excl
  | (p50([ $runs[].baseline.critical_path ])) as $b_cp_p50
  | (maxv([ $runs[].baseline.critical_path ])) as $b_cp_max
  | (p50([ $runs[].candidate.critical_path ])) as $c_cp_p50
  | (maxv([ $runs[].candidate.critical_path ])) as $c_cp_max
  | (p50([ $runs[].baseline.slowest_integration ])) as $b_int_p50
  | (maxv([ $runs[].baseline.slowest_integration ])) as $b_int_max
  | (p50([ $runs[].candidate.slowest_integration ])) as $c_int_p50
  | (maxv([ $runs[].candidate.slowest_integration ])) as $c_int_max
  | (if $n >= 10 and $c_cp_p50 < $b_cp_p50 and $c_cp_max <= $b_cp_max then "PASS" else "FAIL" end) as $a4
  | (if $n >= 10 and $c_int_p50 < $b_int_p50 and $c_int_max <= $b_int_max then "PASS" else "FAIL" end) as $a5
  | "# ADR 0065 / 0066 Comparison Summary",
    "",
    "- Valid pairs: \($n) (A3 requires >= 10)",
    "- Excluded runs: \($excl | length)",
    (if ($excl | length) > 0 then
       "",
       "## Excluded Runs",
       "",
       "| Run ID | Reason |",
       "| --- | --- |",
       ($excl[] | split("\t") | "| \(.[0]) | \(.[1]) |")
     else empty end),
    "",
    "## Critical Path & Integration Summary (A3..A5)",
    "",
    "| Metric | Baseline (s) | Candidate (s) | Diff (s) | Gate |",
    "| --- | ---: | ---: | ---: | --- |",
    "| Critical path p50 (ceil(n/2)) | \($b_cp_p50 // "-") | \($c_cp_p50 // "-") | \(fmt_diff($b_cp_p50; $c_cp_p50)) | A4: \($a4) |",
    "| Critical path max | \($b_cp_max // "-") | \($c_cp_max // "-") | \(fmt_diff($b_cp_max; $c_cp_max)) | A4: \($a4) |",
    "| Slowest integration p50 | \($b_int_p50 // "-") | \($c_int_p50 // "-") | \(fmt_diff($b_int_p50; $c_int_p50)) | A5: \($a5) |",
    "| Slowest integration max | \($b_int_max // "-") | \($c_int_max // "-") | \(fmt_diff($b_int_max; $c_int_max)) | A5: \($a5) |",
    "",
    "## Per-Run Pairs",
    "",
    "| Run ID | Classify (s) | Base CP (s) | Base Slowest | Cand CP (s) | Cand Slowest | Base Int Max (s) | Cand Int Max (s) |",
    "| --- | ---: | ---: | --- | ---: | --- | ---: | ---: |",
    ($runs[] | "| \(.run_id) | \(.classify_sec) | \(.baseline.critical_path) | \(.baseline.slowest_job) (\(.baseline.slowest_sec)s) | \(.candidate.critical_path) | \(.candidate.slowest_job) (\(.candidate.slowest_sec)s) | \(.baseline.slowest_integration) | \(.candidate.slowest_integration) |")
' "$tmp/valid_runs.json"

if [ -s "$tmp/details.tsv" ]; then
    printf '\n## Job Step & Log Breakdown (A6)\n\n'
    printf '| Run ID | Side | Job | Cache Restore (s) | Cache Save (s) | Finished Build (s) | Test Exec (s) | adr0038 (s) | adr0039 (s) |\n'
    printf '| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n'
    while IFS="$(printf '\t')" read -r run_id side job_short restore_sec save_sec build_sec test_sec a38 a39; do
        printf '| %s | %s | %s | %s | %s | %s | %s | %s | %s |\n' \
            "$run_id" "$side" "$job_short" "$restore_sec" "$save_sec" "$build_sec" "$test_sec" "$a38" "$a39"
    done < "$tmp/details.tsv"
fi
