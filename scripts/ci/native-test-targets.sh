#!/bin/sh
# Select the emet integration-test targets for a native CI job (ADR 0053, ADR 0058).
set -eu

usage() {
    printf 'usage: %s {list|run} {0|1|wasi|lsp}\n' "$0" >&2
    exit 2
}

[ "$#" -eq 2 ] || usage
mode=$1
shard=$2
case "$mode" in list | run) ;; *) usage ;; esac
case "$shard" in 0 | 1 | wasi | lsp) ;; *) usage ;; esac

cd "$(dirname "$0")/../.."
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
selected=$(printf '%s\n' "$sorted" | LC_ALL=C awk -v shard="$shard" '
    BEGIN {
        required["adr0030"] = "lsp"
        for (i = 37; i <= 41; i++) required[sprintf("adr%04d", i)] = "wasi"
    }
    {
        if (seen[$0]++) {
            printf "native-test-targets: duplicate target: %s\n", $0 > "/dev/stderr"
            failed = 1
            next
        }
        if ($0 in required) {
            if (shard == required[$0]) print
        } else if (shard == "0" || shard == "1") {
            print
        }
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

case "$shard" in
    0 | 1)
        selected=$(printf '%s\n' "$selected" | jq -Rrs \
            --rawfile weights scripts/ci/native-test-weights.tsv --argjson shard "$shard" '
            def weight_table:
                reduce (split("\n")[] | select(length > 0 and (startswith("#") | not))) as $row
                    ({};
                     ($row | capture("^(?<name>[^\t]+)\t(?<ms>[1-9][0-9]*)$")
                       // error("invalid native test weight row: \($row)")) as $entry
                     | if has($entry.name) then error("duplicate native test weight: \($entry.name)")
                       else .[$entry.name] = ($entry.ms | tonumber)
                       end);

            def median_weight:
                sort | length as $n
                | if $n == 0 then 1
                  else (.[(($n - 1) / 2 | floor)] + .[($n / 2 | floor)]) / 2
                  end;

            ($weights | weight_table) as $recorded
            | (split("\n") | map(select(length > 0))) as $names
            | ([$names[] | $recorded[.] // empty] | median_weight) as $default
            | [$names[] | {name: ., weight: ($recorded[.] // $default)}]
            | sort_by(-.weight, .name)
            | reduce .[] as $target ({totals: [0, 0], assigned: []};
                (if .totals[0] <= .totals[1] then 0 else 1 end) as $index
                | .totals[$index] += $target.weight
                | if $index == $shard then .assigned += [$target.name] else . end)
            | .assigned | sort[]
        ')
        ;;
esac

[ -n "$selected" ] || exit 0
if [ "$mode" = list ]; then
    printf '%s\n' "$selected"
else
    set -- test --locked
    while IFS= read -r name; do
        set -- "$@" --test "$name"
    done <<EOF_NAMES
$selected
EOF_NAMES
    exec cargo "$@"
fi
