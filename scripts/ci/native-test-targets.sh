#!/bin/sh
# Select the emet integration-test targets for a native CI job (ADR 0053).
# The ordinary targets are split between jobs 0 and 1 by the run-time weights
# in scripts/ci/integration-test-weights.tsv, or the table that
# EMET_TEST_WEIGHTS names (Emet ADR 0065).
# The shards stdlib-native and stdlib-wasm hold the tests of the standard library on
# compiled programs (Emet ADR 0157).
# EMET_TEST_PROFILE=dev runs the Cargo tests with `--profile dev`; unset or
# empty keeps Cargo's test profile (Emet ADR 0065).
set -eu

usage() {
    printf 'usage: %s {list|run} {0|1|wasi|wasi-core|wasi-regressions|stdlib-native|stdlib-wasm}\n' "$0" >&2
    exit 2
}

[ "$#" -eq 2 ] || usage
mode=$1
shard=$2
case "$mode" in list | run) ;; *) usage ;; esac
case "$shard" in
    0 | 1 | wasi | wasi-core | wasi-regressions | stdlib-native | stdlib-wasm) ;;
    *) usage ;;
esac

case "${EMET_TEST_PROFILE:-}" in
    '' | dev) ;;
    *)
        printf 'native-test-targets: unsupported EMET_TEST_PROFILE: %s\n' "$EMET_TEST_PROFILE" >&2
        exit 2
        ;;
esac

weights=${EMET_TEST_WEIGHTS:-}
case "$weights" in
    '') ;;
    /*) ;;
    *) weights=$PWD/$weights ;;
esac
cd "$(dirname "$0")/../.."
weights=${weights:-scripts/ci/integration-test-weights.tsv}
[ -f "$weights" ] || {
    printf 'native-test-targets: missing weight table: %s\n' "$weights" >&2
    exit 1
}
metadata=$(cargo metadata --locked --no-deps --format-version 1)
targets=$(printf '%s\n' "$metadata" | jq -er '
    (.workspace_root + "/Cargo.toml") as $manifest
    | [.packages[] | select(.name == "emet" and .manifest_path == $manifest)]
    | if length != 1 then
        error("expected one emet package at the workspace root")
      else
        .[0].targets[]
        | select(.kind | index("test"))
        | .name
        | if type == "string" and length > 0 and (contains("\n") | not) then
            .
          else
            error("invalid Cargo test target name")
          end
      end
')
sorted=$(printf '%s\n' "$targets" | LC_ALL=C sort)
classified=$(printf '%s\n' "$sorted" | LC_ALL=C awk '
    BEGIN {
        required["adr0037"] = "wasi-core"
        for (i = 38; i <= 41; i++) required[sprintf("adr%04d", i)] = "wasi-regressions"
        stdlib["adr0157"] = "stdlib-native"
        stdlib["adr0157_wasm"] = "stdlib-wasm"
    }
    {
        if (seen[$0]++) {
            printf "native-test-targets: duplicate target: %s\n", $0 > "/dev/stderr"
            failed = 1
            next
        }
        if ($0 in required) print required[$0] "\t" $0
        else if ($0 in stdlib) print stdlib[$0] "\t" $0
        else print "normal\t" $0
    }
    END {
        for (name in required) {
            if (!(name in seen)) {
                printf "native-test-targets: missing required target: %s\n", name > "/dev/stderr"
                failed = 1
            }
        }
        exit failed
    }
')

tab=$(printf '\t')
normal=$(printf '%s\n' "$classified" | LC_ALL=C awk -F "$tab" '$1 == "normal" { print $2 }')
# Weigh each ordinary target: the table's weight, else the median of the table
# weights of the current targets (the ceil(n/2)-th in ascending order), else 1.
weighted=$(printf '%s\n' "$normal" | LC_ALL=C awk -F "$tab" -v table="$weights" '
    function fail(message) {
        printf "native-test-targets: %s:%d: %s\n", table, line, message > "/dev/stderr"
        failed = 1
        exit 1
    }
    BEGIN {
        while ((status = getline row < table) > 0) {
            line++
            if (row ~ /^#/ || row == "") continue
            fields = split(row, field, "\t")
            if (fields != 2 || field[1] == "") fail("expected a target name and a weight")
            if (field[2] !~ /^[1-9][0-9]*$/) fail("weight must be a positive integer: " field[2])
            if (field[1] in weight) fail("duplicate target: " field[1])
            weight[field[1]] = field[2] + 0
        }
        if (status < 0) fail("cannot read the weight table")
    }
    $0 != "" {
        names[++count] = $0
        if ($0 in weight) known[++present] = weight[$0]
    }
    END {
        if (failed) exit 1
        for (i = 2; i <= present; i++) {
            value = known[i]
            for (j = i - 1; j >= 1 && known[j] > value; j--) known[j + 1] = known[j]
            known[j + 1] = value
        }
        fallback = present ? known[int((present + 1) / 2)] : 1
        for (i = 1; i <= count; i++) {
            name = names[i]
            print ((name in weight) ? weight[name] : fallback) "\t" name
        }
    }
')
# Heaviest first, ties by name; each target joins the lighter job, job 0 on ties.
assigned=$(printf '%s\n' "$weighted" | LC_ALL=C sort -t "$tab" -k1,1nr -k2,2 | LC_ALL=C awk -F "$tab" '
    $0 != "" {
        job = (total[1] < total[0]) ? 1 : 0
        total[job] += $1
        print job "\t" $2
    }
')
selected=$({
    printf '%s\n' "$classified" | LC_ALL=C awk -F "$tab" -v shard="$shard" '
        $1 != "normal" && (shard == $1 || (shard == "wasi" && $1 ~ /^wasi-/)) { print $2 }
    '
    printf '%s\n' "$assigned" | LC_ALL=C awk -F "$tab" -v shard="$shard" '
        $1 == shard { print $2 }
    '
} | LC_ALL=C sort)

if [ -z "$selected" ]; then
    case "$shard" in
        stdlib-*)
            printf 'native-test-targets: no target for the shard: %s\n' "$shard" >&2
            exit 1
            ;;
    esac
    exit 0
fi
if [ "$mode" = list ]; then
    printf '%s\n' "$selected"
elif [ "$shard" = wasi-core ]; then
    work=$(mktemp -d "${TMPDIR:-/tmp}/emet-wasi-core.XXXXXX")
    trap 'rm -rf "$work"' EXIT HUP INT TERM
    # Keep the settings of Cargo's test profile without linking the host library.
    CARGO_MANIFEST_DIR="$PWD" rustc --edition=2024 --test \
        -C opt-level=3 -C debuginfo=2 -C debug-assertions=yes -C overflow-checks=yes \
        tests/adr0037.rs -o "$work/adr0037"
    "$work/adr0037"
else
    set -- test --locked
    # Report the acceptance tests even when an earlier integration target fails.
    case "$shard" in
        0 | 1) set -- "$@" --no-fail-fast ;;
    esac
    if [ -n "${EMET_TEST_PROFILE:-}" ]; then
        set -- "$@" --profile "$EMET_TEST_PROFILE"
    fi
    while IFS= read -r name; do
        set -- "$@" --test "$name"
    done <<EOF_NAMES
$selected
EOF_NAMES
    exec cargo "$@"
fi
