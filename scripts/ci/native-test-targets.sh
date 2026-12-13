#!/bin/sh
# Select the emet integration-test targets for a native CI job (ADR 0053).
set -eu

usage() {
    printf 'usage: %s {list|run} {0|1|wasi|wasi-core|wasi-regressions|lsp}\n' "$0" >&2
    exit 2
}

[ "$#" -eq 2 ] || usage
mode=$1
shard=$2
case "$mode" in list | run) ;; *) usage ;; esac
case "$shard" in 0 | 1 | wasi | wasi-core | wasi-regressions | lsp) ;; *) usage ;; esac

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
        required["adr0037"] = "wasi-core"
        for (i = 38; i <= 41; i++) required[sprintf("adr%04d", i)] = "wasi-regressions"
    }
    {
        if (seen[$0]++) {
            printf "native-test-targets: duplicate target: %s\n", $0 > "/dev/stderr"
            failed = 1
            next
        }
        if ($0 in required) {
            if (shard == required[$0] || (shard == "wasi" && required[$0] != "lsp")) print
        } else {
            if (shard == ordinal % 2) print
            ordinal++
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
