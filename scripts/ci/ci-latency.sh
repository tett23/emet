#!/bin/sh
# Collect and summarize PR CI critical-path latency (excluding queue wait) and
# report P95 in seconds (ADR 0030).
# Usage:
#   sh scripts/ci/ci-latency.sh collect [OWNER/REPO]
#   sh scripts/ci/ci-latency.sh p95 [FILE]
#   sh scripts/ci/ci-latency.sh summary FILE
set -eu

cd "$(dirname "$0")/../.."

usage() {
    printf 'usage: %s {collect [OWNER/REPO]|p95 [FILE]|summary FILE}\n' "$0" >&2
    exit 2
}

compute_records() {
    jq '
      def ts:
        if type == "string" then try fromdateiso8601 catch null else null end;
      def exec_sec:
        (.started_at | ts) as $s
        | (.completed_at | ts) as $e
        | if $s != null and $e != null and $e >= $s then ($e - $s) else null end;
      def eval_run:
        . as $run
        | [ .jobs[] | select(.conclusion != "skipped") ] as $active
        | ($active | map(select(.name == "rust" or .name == "rust-test"))) as $rust_jobs
        | if ($rust_jobs | length) == 0 then null
          else
            ([ $active[] | select(.name == "classify") | exec_sec ] | .[0] // 0) as $classify_sec
            | [ $active[] | select(.name != "classify") | {name, sec: exec_sec} ] as $downstream
            | if ($downstream | length) == 0 or any($downstream[]; .sec == null) then null
              else
                ($downstream | max_by([.sec, .name])) as $slowest
                | {
                    id: $run.id,
                    created_at: $run.created_at,
                    elapsed: ($classify_sec + $slowest.sec),
                    job: $slowest.name,
                    execution: $slowest.sec
                  }
              end
          end;
      [ .[]
        | select(.conclusion == "success")
        | eval_run
      ] as $evaluated
      | [ $evaluated[] | select(. != null) ]
      | sort_by([.created_at, .id]) | reverse | .[:20] as $runs
      | ($runs | length) as $count
      | {
          count: $count,
          missing: ([ $evaluated[] | select(. == null) ] | length),
          p95: (if $count == 0 then null
                else ($runs | map(.elapsed) | sort)[(($count * 95 / 100) | ceil) - 1]
                end),
          runs: $runs
        }
    ' "$1"
}

cmd_collect() {
    repo=${1:-${GITHUB_REPOSITORY:-tett23/emet}}
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-ci-latency.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT HUP INT TERM
    : > "$tmp/attempts"
    page=1
    while [ "$page" -le 5 ]; do
        gh api "repos/$repo/actions/workflows/ci.yml/runs?event=pull_request&status=completed&per_page=30&page=$page" \
            > "$tmp/page.json"
        jq -r '.workflow_runs[] | [.id, .created_at, .run_attempt, (.conclusion // "")] | @tsv' \
            "$tmp/page.json" > "$tmp/runs"

        while IFS="$(printf '\t')" read -r run_id created_at attempt conclusion; do
            [ -n "$run_id" ] || continue
            if [ "$attempt" -ne 1 ]; then
                conclusion=$(gh api "repos/$repo/actions/runs/$run_id/attempts/1" --jq '.conclusion // ""')
            fi
            [ "$conclusion" = "success" ] || continue
            gh api "repos/$repo/actions/runs/$run_id/attempts/1/jobs?per_page=100" \
                > "$tmp/jobs.json"
            jq -c --argjson id "$run_id" --arg created "$created_at" --arg conclusion "$conclusion" '{
                id: $id,
                created_at: $created,
                conclusion: $conclusion,
                jobs: [.jobs[] | {name, conclusion, started_at, completed_at}]
            }' "$tmp/jobs.json" >> "$tmp/attempts"
        done < "$tmp/runs"

        jq -s . "$tmp/attempts" > "$tmp/attempts.json"
        compute_records "$tmp/attempts.json" > "$tmp/records.json"
        if jq -e '.count >= 20' "$tmp/records.json" > /dev/null 2>&1 \
            || jq -e '.workflow_runs | length < 30' "$tmp/page.json" > /dev/null 2>&1; then
            cat "$tmp/records.json"
            return 0
        fi
        page=$((page + 1))
    done
    cat "$tmp/records.json"
}

cmd_p95() {
    file=${1:-${EMET_CI_LATENCY_RECORDS:-}}
    if [ -z "$file" ]; then
        printf 'ci-latency: EMET_CI_LATENCY_RECORDS is not set\n' >&2
        exit 1
    fi
    if [ ! -f "$file" ]; then
        printf 'ci-latency: records file not found: %s\n' "$file" >&2
        exit 1
    fi
    if ! val=$(jq -er '
        if type != "object" or (.count | type) != "number" or .count < 1 or (.p95 | type) != "number" then
            error("invalid or empty latency records")
        else
            .p95
        end
    ' "$file" 2>/dev/null); then
        printf 'ci-latency: invalid or empty latency records in %s\n' "$file" >&2
        exit 1
    fi
    printf '%s\n' "$val"
}

cmd_summary() {
    file=${1:-${EMET_CI_LATENCY_RECORDS:-}}
    if [ -z "$file" ] || [ ! -f "$file" ]; then
        printf 'ci-latency: summary file not found\n' >&2
        exit 1
    fi
    jq -r '
      "Completed non-docs PR CI runs: \(.count). Skipped/incomplete: \(.missing // 0).",
      (if .count >= 1 and (.p95 | type) == "number" then
         "P95 critical-path execution: \(.p95) s (budget <= 300 s)."
       else
         "No CI timing record available."
       end),
      "",
      "| Run | Critical path (s) | Slowest job | Job execution (s) |",
      "| --- | ---: | --- | ---: |",
      ((.runs // [])[] | "| \(.id) | \(.elapsed) | \(.job) | \(.execution // "—") |")
    ' "$file"
}

[ "$#" -ge 1 ] || usage
case "$1" in
    collect)
        [ "$#" -le 2 ] || usage
        cmd_collect "${2:-}"
        ;;
    p95)
        [ "$#" -le 2 ] || usage
        cmd_p95 "${2:-}"
        ;;
    summary)
        [ "$#" -eq 2 ] || usage
        cmd_summary "$2"
        ;;
    records)
        [ "$#" -eq 2 ] || usage
        compute_records "$2"
        ;;
    *) usage ;;
esac
