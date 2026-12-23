#!/bin/sh
# Measure the sizes and the times of four programs with one or more emet executables
# (Emet ADR 0157 A7): the size of the native executable and of the Wasm module in bytes,
# and the CPU time of `emet build` and `emet check` in seconds, the median of RUNS runs
# (default 5). A program that an executable cannot build has `-` for its size.
# Usage: sh scripts/bench/stdlib-size.sh NATIVE_TARGET EMET...
set -eu

[ "$#" -ge 2 ] || {
    printf 'usage: %s NATIVE_TARGET EMET...\n' "$0" >&2
    exit 2
}
target=$1
shift
runs=${RUNS:-5}
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-stdlib-size.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM

program() {
    printf 'import std::Prelude\nimport std::%b\n\npub main :: Int\nmain = %s\n' "$2" "$3" > "$work/$1.emet"
}
printf 'pub main :: Int\nmain = 1\n' > "$work/one.emet"
program words "String\nimport std::List" 'List.length (String.words "a b c")'
program insert Map 'Map.size (Map.insert 1 2 Map.empty)'
program upper Char "Char.toUpper 'a' == 'A' ? 1 : 0"

# The median of the CPU times of `"$@"`.
cpu() {
    i=0
    : > "$work/times"
    while [ "$i" -lt "$runs" ]; do
        { time -p sh -c '"$@" > /dev/null 2>&1 || true' sh "$@"; } 2>&1 |
            awk '$1 == "user" || $1 == "sys" { t += $2 } END { printf "%.2f\n", t }' >> "$work/times"
        i=$((i + 1))
    done
    sort -n "$work/times" | awk '{ t[NR] = $1 } END { print t[int((NR + 1) / 2)] }'
}

size() {
    rm -f "$work/out"
    if "$@" -o "$work/out" > /dev/null 2>&1; then
        wc -c < "$work/out" | tr -d ' '
    else
        printf -- '-\n'
    fi
}

printf 'emet\tprogram\tnative bytes\twasm bytes\tbuild s\tcheck s\n'
for emet do
    for name in one words insert upper; do
        native=$(size "$emet" build "$work/$name.emet" --emit exe --target "$target")
        wasm=$(size "$emet" build "$work/$name.emet" --emit wasm --target wasm32-wasip1)
        build=$(cpu "$emet" build "$work/$name.emet" --emit wasm --target wasm32-wasip1 -o "$work/out")
        check=$(cpu "$emet" check "$work/$name.emet")
        printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$emet" "$name" "$native" "$wasm" "$build" "$check"
    done
done
