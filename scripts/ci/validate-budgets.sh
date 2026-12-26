#!/bin/sh
# Measure release LSP budgets, warn on overruns (Emet ADR 0073), check the
# parse count of `emet check` (Emet ADR 0138), and check the measurement
# plumbing with simulated CI data.
set -eu

cd "$(dirname "$0")/../.."
budget_check=${1:-.budget-tools/bin/budget-check}

if [ ! -f "$budget_check" ]; then
    printf 'validate-budgets: budget-check not found at %s\n' "$budget_check" >&2
    exit 1
fi
if [ ! -x "${EMET_BIN-}" ]; then
    printf 'validate-budgets: EMET_BIN must be a previously built release executable\n' >&2
    exit 1
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-budget-validate.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

jq -n '{count: 20, p95: 300}' > "$tmp/records.json"
EMET_CI_LATENCY_RECORDS="$tmp/records.json" \
    sh "$budget_check" --measure-to "$tmp/result" docs/budgets.md

LC_ALL=C awk -F "$(printf '\037')" '
    BEGIN {
        lsp["sh scripts/bench/lsp-budget.sh didChange"]
        lsp["sh scripts/bench/lsp-budget.sh semanticTokens"]
        lsp["sh scripts/bench/lsp-budget.sh hover"]
        lsp["sh scripts/bench/lsp-budget.sh completion"]
        mock_ci = "sh scripts/ci/ci-latency.sh p95"
        skip_budget = "sh scripts/ci/test-skip-count.sh"
        parse_count = "sh scripts/bench/check-parse-count.sh"
        check_memory = "sh scripts/bench/check-memory.sh"
    }
    function fail(message) {
        print "validate-budgets: " message > "/dev/stderr"
        failed = 1
    }
    NR > 1 {
        if (NF != 8 || $1 != "R" || $4 != "<=" || $8 !~ /^[0-9]+([.][0-9]+)?$/) {
            fail("invalid measurement: " $0)
        } else {
            command = $6
            if (seen[command]++) {
                fail("duplicate measurement: " command)
            }
            if (command in lsp) {
                if ($5 != "16") {
                    fail($2 " limit = " $5 " (expected 16 ms)")
                } else if ($8 + 0 > 16) {
                    # Overruns warn without failing; Budget CI files the issue (Emet ADR 0073).
                    printf "::warning::LSP budget exceeded: %s = %s ms (limit %s ms)\n", $2, $8, $5
                }
            } else if (command == mock_ci) {
                if ($5 != "300" || $8 + 0 != 300) {
                    fail("invalid simulated CI result: " $8)
                }
            } else if (command == skip_budget) {
                if ($5 != "0" || $8 + 0 != 0) {
                    fail("skipped test count must be 0, got: " $8)
                }
            } else if (command == parse_count) {
                # The parses besides the stdlib modules of `emet check` (Emet ADR 0138).
                if ($5 != "2" || $8 + 0 > 2) {
                    fail("emet check parse count must be at most 2, got: " $8)
                }
            } else if (command == check_memory) {
                if ($5 != "1000000000") {
                    fail("1600-call memory limit = " $5 " (expected 1000000000 bytes)")
                } else if ($8 + 0 > 1000000000) {
                    # Budget CI records the violation as an issue (Emet ADR 0178).
                    printf "::warning::check memory budget exceeded: %s bytes (limit %s bytes)\n", $8, $5
                }
            } else if (index(command, "sh scripts/bench/numeric-insns.sh ") == 1) {
                # Like the LSP budgets, overruns warn without failing (Emet ADR 0158).
                if ($8 + 0 > $5 + 0) {
                    printf "::warning::numeric budget exceeded: %s = %s (limit %s)\n", $2, $8, $5
                }
            } else {
                fail("unexpected measurement: " command)
            }
            printf "validate-budgets: %s = %s (%s %s)\n", $2, $8, $4, $5
        }
    }
    END {
        for (command in lsp) {
            if (seen[command] != 1) fail("expected one measurement: " command)
        }
        if (seen[mock_ci] != 1) fail("expected one simulated CI measurement")
        if (seen[skip_budget] != 1) fail("expected one skipped test count measurement")
        if (seen[parse_count] != 1) fail("expected one emet check parse count measurement")
        if (seen[check_memory] != 1) fail("expected one 1600-call memory measurement")
        exit failed
    }
' "$tmp/result"
