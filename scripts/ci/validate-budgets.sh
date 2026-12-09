#!/bin/sh
# Validate docs/budgets.md and measurement scripts against bin/budget-check
# using simulated CI records (count: 20, p95: 300) and real release LSP checks.
set -eu

cd "$(dirname "$0")/../.."
budget_check=${1:-.budget-tools/bin/budget-check}

if [ ! -f "$budget_check" ]; then
    printf 'validate-budgets: budget-check not found at %s\n' "$budget_check" >&2
    exit 1
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-budget-validate.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

jq -n '{count: 20, p95: 300}' > "$tmp/records.json"
EMET_CI_LATENCY_RECORDS="$tmp/records.json" \
    sh "$budget_check" --measure-to "$tmp/result" docs/budgets.md

awk -F "$(printf '\037')" '
    NR > 1 {
        if (NF != 8 || $1 != "R") {
            print "validate-budgets: invalid row: " $0 > "/dev/stderr"
            failed = 1
        } else {
            measured++
            printf "validate-budgets: %s = %s (%s %s)\n", $2, $8, $4, $5
        }
    }
    END {
        if (failed || measured != 5) {
            printf "validate-budgets: expected 5 R rows, got %d\n", measured > "/dev/stderr"
            exit 1
        }
    }
' "$tmp/result"
