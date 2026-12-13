#!/bin/sh
# Run the successfully built targets of an Emet ADR 0055 fuzz pair.
set -eu

test "$#" -eq 4 || {
    printf 'usage: %s FIRST SECOND FIRST_BUILD_OUTCOME SECOND_BUILD_OUTCOME\n' "$0" >&2
    exit 2
}
first=$1
second=$2
first_build=$3
second_build=$4

for target in "$first" "$second"; do
    case "$target" in
        ''|*[!A-Za-z0-9_]*)
            printf 'fuzz: invalid target name: %s\n' "$target" >&2
            exit 2
            ;;
    esac
done
if [ "$first" = "$second" ]; then
    printf 'fuzz: duplicate target: %s\n' "$first" >&2
    exit 2
fi

root=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
logs=$(mktemp -d "${TMPDIR:-/tmp}/emet-fuzz-pair.XXXXXX")
trap 'rm -rf "$logs"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
first_pid=
second_pid=
if [ "$first_build" = success ]; then
    sh "$root/fuzz/run.sh" "$first" 30 > "$logs/$first" 2>&1 &
    first_pid=$!
fi
if [ "$second_build" = success ]; then
    sh "$root/fuzz/run.sh" "$second" 30 > "$logs/$second" 2>&1 &
    second_pid=$!
fi

report() {
    if [ -z "$2" ]; then
        printf 'fuzz %s: build ended with %s\n' "$1" "$3" >&2
        return 1
    fi
    result=0
    wait "$2" || result=$?
    printf '=== fuzz smoke: %s ===\n' "$1"
    cat "$logs/$1"
    if [ "$result" -ne 0 ]; then
        printf 'fuzz %s: smoke test exited with %s\n' "$1" "$result" >&2
    fi
    return "$result"
}

failed=0
report "$first" "$first_pid" "$first_build" || failed=1
report "$second" "$second_pid" "$second_build" || failed=1
exit "$failed"
