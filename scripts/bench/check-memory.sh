#!/bin/sh
# Measure the 1600-call check RSS in bytes (Emet ADR 0176 A1, ADR 0178).
set -eu

[ "$#" -eq 0 ] || {
    printf 'usage: %s\n' "$0" >&2
    exit 2
}

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
bin=${EMET_BIN:-$root/target/release/emet}
[ -x "$bin" ] || {
    printf '%s: EMET_BIN is not executable: %s\n' "$0" "$bin" >&2
    exit 1
}
[ -n "${LIBPEGHS:-}" ] && [ -f "$LIBPEGHS" ] || {
    printf '%s: LIBPEGHS must name the pinned shared library\n' "$0" >&2
    exit 1
}

prefix=$(CDPATH= cd -- "$(dirname "$LIBPEGHS")/../.." && pwd)
pin=$(sed -n 's/^peg_hs_rev=//p' "$root/scripts/setup-peg-hs.sh")
[ -n "$pin" ] && [ "$(cat "$prefix/REVISION" 2>/dev/null || true)" = "$pin" ] || {
    printf '%s: LIBPEGHS REVISION does not match scripts/setup-peg-hs.sh\n' "$0" >&2
    exit 1
}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-memory.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
awk 'BEGIN {
    for (i = 0; i < 1600; i++) {
        printf "f%d :: Eq a => a -> Bool\nf%d x = f%d x\n\n", i, i, i + 1
    }
    print "f1600 :: Eq a => a -> Bool\nf1600 x = x == x"
    print "\npub main :: Bool\nmain = f0 1"
}' > "$tmp/chain.emet"
[ "$(wc -c < "$tmp/chain.emet")" -eq 70347 ] || {
    printf '%s: the 1600-call input changed\n' "$0" >&2
    exit 1
}

case $(uname -s) in
    Linux)
        if ! (
            ulimit -s 8176
            unset GHCRTS
            /usr/bin/time -f '%M' -o "$tmp/rss" "$bin" check "$tmp/chain.emet" \
                > "$tmp/stdout" 2> "$tmp/stderr"
        ); then
            cat "$tmp/stderr" >&2
            exit 1
        fi
        kib=$(cat "$tmp/rss")
        case $kib in
            '' | *[!0-9]*) printf '%s: invalid RSS in KiB: %s\n' "$0" "$kib" >&2; exit 1 ;;
        esac
        awk -v kib="$kib" 'BEGIN { printf "%.0f\n", kib * 1024 }'
        ;;
    Darwin)
        if ! (
            ulimit -s 8176
            unset GHCRTS
            /usr/bin/time -l "$bin" check "$tmp/chain.emet" \
                > "$tmp/stdout" 2> "$tmp/stderr"
        ); then
            cat "$tmp/stderr" >&2
            exit 1
        fi
        bytes=$(awk '/maximum resident set size/ { print $1 }' "$tmp/stderr")
        case $bytes in
            '' | *[!0-9]*) printf '%s: invalid RSS in bytes: %s\n' "$0" "$bytes" >&2; exit 1 ;;
        esac
        printf '%s\n' "$bytes"
        ;;
    *)
        printf '%s: unsupported OS: %s\n' "$0" "$(uname -s)" >&2
        exit 1
        ;;
esac
