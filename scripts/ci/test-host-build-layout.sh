#!/bin/sh
# Check the dedicated host-build layout without compiling the Emet library.
set -eu

cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-ci-host-builds.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM

adr0060_i1_wasi_core_without_host_library() {
    CARGO_MANIFEST_DIR="$PWD" rustc --edition=2024 --test tests/adr0037.rs \
        -o "$work/wasi-check"
    "$work/wasi-check" --list > "$work/wasi-tests"
    grep -F 'adr0037_i1_wasm32_wasip1_staticlib_builds_cleanly: test' "$work/wasi-tests" >/dev/null
    grep -F 'adr0037_i2_wasi_staticlib_exports_c_abi_and_cargo_only_mimoid: test' "$work/wasi-tests" >/dev/null
    grep -F 'adr0037_a1_wasi_runtime_compiles_without_warnings_and_produces_staticlib: test' "$work/wasi-tests" >/dev/null
    if grep -F 'adr0037_i3_native_os_and_musl_runtime_tests_preserved' "$work/wasi-tests"; then
        printf '%s\n' 'The WASI standalone suite must run without the native OS test' >&2
        return 1
    fi
}

adr0060_i2_native_regressions() {
    for shard in 0 1; do
        sh scripts/ci/native-test-targets.sh list "$shard"
    done > "$work/native-tests"
    test "$(grep -Fxc 'adr0030' "$work/native-tests")" = 1
    test "$(grep -Fxc 'adr0037_native' "$work/native-tests")" = 1
    test "$(sh scripts/ci/native-test-targets.sh list wasi-core)" = adr0037
}

adr0073_i2_i3_lsp_budget_results() {
    cat > "$work/budget-check" <<'BUDGET'
#!/bin/sh
set -eu
test "$1" = --measure-to
jq -e '.count==20 and .p95==300' "$EMET_CI_LATENCY_RECORDS" >/dev/null
sep=$(printf '\037')
row() {
    printf 'R%s%s%sms%s<=%s%s%s%s%sADR%s%s\n' \
        "$sep" "$1" "$sep" "$sep" "$sep" "$2" "$sep" "$3" "$sep" "$sep" "$4"
}
{
    printf 'budget-check-results-v1\n'
    for op in didChange semanticTokens hover completion; do
        limit=16
        if [ "$op" = hover ]; then
            case "${TEST_RESULT:-}" in
                missing) continue ;;
                duplicate) op=didChange ;;
            esac
            value=${TEST_RESULT:-16}
            [ "$value" != duplicate ] || value=16
            limit=${TEST_LIMIT:-16}
        else
            value=1
        fi
        row "$op" "$limit" "sh scripts/bench/lsp-budget.sh $op" "$value"
    done
    if [ -n "${TEST_EXTRA:-}" ]; then
        row extra 16 'sh scripts/bench/lsp-budget.sh extra' 1
    fi
    row CI 300 'sh scripts/ci/ci-latency.sh p95' "${MOCK_CI_RESULT:-300}"
    row skip 0 'sh scripts/ci/test-skip-count.sh' "${MOCK_SKIP_RESULT:-0}"
    row parse 2 'sh scripts/bench/check-parse-count.sh' "${MOCK_PARSE_RESULT:-2}"
    row memory "${MOCK_MEMORY_LIMIT:-1000000000}" 'sh scripts/bench/check-memory.sh' "${MOCK_MEMORY_RESULT:-739049472}"
} > "$2"
BUDGET
    validate() {
        env "$@" EMET_BIN=/bin/sh sh scripts/ci/validate-budgets.sh "$work/budget-check" > "$work/result" 2>&1
    }
    warnings() {
        grep -c '^::warning::' "$work/result" || true
    }

    validate || { cat "$work/result" >&2; return 1; }
    if [ "$(warnings)" != 0 ]; then
        printf '%s\n' 'Expected no budget warning at exactly 16 ms' >&2
        return 1
    fi

    validate TEST_RESULT=16.001 || {
        cat "$work/result" >&2
        printf '%s\n' 'Expected LSP validation to pass a 16.001 ms hover with a warning' >&2
        return 1
    }
    if [ "$(warnings)" != 1 ] ||
        ! grep -q '^::warning::.*hover.*16[.]001.*16' "$work/result"; then
        cat "$work/result" >&2
        printf '%s\n' 'Expected exactly one hover warning naming the value and the limit' >&2
        return 1
    fi

    if validate TEST_LIMIT=15; then
        printf '%s\n' 'Expected LSP validation to reject a limit other than 16' >&2
        return 1
    fi
    for bad in missing duplicate NaN; do
        if validate TEST_RESULT="$bad"; then
            printf 'Expected LSP validation to reject %s\n' "$bad" >&2
            return 1
        fi
    done
    if validate TEST_EXTRA=1; then
        printf '%s\n' 'Expected LSP validation to reject an unexpected measurement' >&2
        return 1
    fi
    if validate MOCK_SKIP_RESULT=1; then
        printf '%s\n' 'Expected validation to reject a non-zero skipped test count' >&2
        return 1
    fi
    if validate MOCK_PARSE_RESULT=3; then
        printf '%s\n' 'Expected validation to reject an emet check parse count above 2 (Emet ADR 0138)' >&2
        return 1
    fi
    if validate MOCK_MEMORY_LIMIT=1000000001; then
        printf '%s\n' 'Expected validation to reject a changed memory limit (Emet ADR 0176)' >&2
        return 1
    fi
    validate MOCK_MEMORY_RESULT=1000000001 || {
        cat "$work/result" >&2
        printf '%s\n' 'Expected a memory overrun to warn without failing' >&2
        return 1
    }
    if [ "$(warnings)" != 1 ] ||
        ! grep -q '^::warning::check memory budget exceeded: 1000000001 bytes (limit 1000000000 bytes)' "$work/result"; then
        cat "$work/result" >&2
        printf '%s\n' 'Expected one memory overrun warning with the value and limit' >&2
        return 1
    fi
    if validate MOCK_CI_RESULT=299; then
        printf '%s\n' 'Expected LSP validation to reject the wrong simulated CI result' >&2
        return 1
    fi
}

case "${1-}" in
    wasi) adr0060_i1_wasi_core_without_host_library ;;
    native) adr0060_i2_native_regressions ;;
    lsp) adr0073_i2_i3_lsp_budget_results ;;
    '')
        adr0060_i1_wasi_core_without_host_library
        adr0060_i2_native_regressions
        adr0073_i2_i3_lsp_budget_results ;;
    *) exit 2 ;;
esac
