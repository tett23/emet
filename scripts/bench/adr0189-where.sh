#!/bin/sh
# The instructions of compiled programs with `where` bindings, before and after a change
# (Emet ADR 0189). macOS only, because `/usr/bin/time -l` gives the instructions.
# Usage: adr0189-where.sh <emet before> <emet after> [runs]
set -eu

before=$1
after=$2
runs=${3:-3}
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The median of the instructions of `runs` runs of the program.
instructions() {
    "$1" > "$work/out"
    run=0
    while [ "$run" -lt "$runs" ]; do
        /usr/bin/time -l "$1" 2>&1 > /dev/null | awk '/instructions retired/ { print $1 }'
        run=$((run + 1))
    done | sort -n | awk '{ v[NR] = $1 } END { print v[int((NR + 1) / 2)] }'
}

printf 'program\tbefore\tafter\tratio\n'
for src in "$here"/fixtures/adr0189-*.emet; do
    name=$(basename "$src" .emet)
    "$before" build "$src" --emit exe --target aarch64-apple-darwin -o "$work/before" > /dev/null
    "$after" build "$src" --emit exe --target aarch64-apple-darwin -o "$work/after" > /dev/null
    b=$(instructions "$work/before")
    cp "$work/out" "$work/expected"
    a=$(instructions "$work/after")
    cmp "$work/expected" "$work/out"
    awk -v n="$name" -v b="$b" -v a="$a" \
        'BEGIN { printf "%s\t%.3f G\t%.3f G\t%.3f\n", n, b / 1e9, a / 1e9, a / b }'
done
