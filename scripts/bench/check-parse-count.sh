#!/bin/sh
# Count the parses that `emet check` runs on a two-line file, besides those of
# the standard library modules (Emet ADR 0138).
#
# libpeghs is turned off, and PEG_HS points at a wrapper that logs each run of
# the real peg-hs (the caller's PEG_HS, else peg-hs on PATH) before running it.
# The output is the number of logged runs minus the number of .emet files under
# stdlib/. EMET_BIN names the emet executable (default target/release/emet).
# Usage: sh scripts/bench/check-parse-count.sh
set -eu

[ "$#" -eq 0 ] || {
    printf 'usage: %s\n' "$0" >&2
    exit 2
}

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
bin=${EMET_BIN:-$root/target/release/emet}
if [ ! -x "$bin" ]; then
    printf 'check-parse-count: emet executable not found: %s\n' "$bin" >&2
    exit 1
fi

real=${PEG_HS:-}
if [ -z "$real" ]; then
    real=$(command -v peg-hs || true)
fi
if [ -z "$real" ] || [ ! -f "$real" ]; then
    printf 'check-parse-count: peg-hs not found via PEG_HS or PATH\n' >&2
    exit 1
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-parse-count.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM

log=$tmp/runs.log
: > "$log"
wrapper=$tmp/peg-hs
{
    printf '#!/bin/sh\n'
    printf "printf 'run\\\\n' >> '%s'\n" "$log"
    printf "exec '%s' \"\$@\"\n" "$real"
} > "$wrapper"
chmod +x "$wrapper"

printf 'x :: Int\nx = 1\n' > "$tmp/Two.emet"

if ! (
    cd "$tmp"
    unset LIBPEGHS PEGHS_LIB_DIR
    PEG_HS=$wrapper "$bin" check Two.emet > "$tmp/check.out" 2>&1
); then
    printf 'check-parse-count: emet check failed:\n' >&2
    cat "$tmp/check.out" >&2
    exit 1
fi

runs=$(wc -l < "$log" | tr -d ' ')
modules=$(find "$root/stdlib" -type f -name '*.emet' | wc -l | tr -d ' ')
printf '%s\n' "$((runs - modules))"
