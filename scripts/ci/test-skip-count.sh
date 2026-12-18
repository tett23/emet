#!/bin/sh
# Count skipped/ignored Rust tests across source and test trees (Emet ADR 0102).
set -eu

root=${1:-${EMET_SKIP_CHECK_ROOT:-$(dirname "$0")/../..}}
count=0

for dir in src tests benches examples fuzz; do
    target="$root/$dir"
    [ -d "$target" ] || continue
    matches=$(
        find "$target" -type f -name '*.rs' -print0 \
            | xargs -0 grep -hE '^[[:space:]]*#\[(cfg_attr\([^)]*,[[:space:]]*ignore([[:space:]]*=[^)]*)?\)|ignore([[:space:]]*=[^]]*)?)\]' 2>/dev/null \
            | wc -l \
            | tr -d ' '
    )
    count=$((count + matches))
done

printf '%s\n' "$count"
