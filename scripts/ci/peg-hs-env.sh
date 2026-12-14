#!/bin/sh
# Make the pinned peg-hs available to a CI job (Emet ADR 0063).
#
# Usage: sh scripts/ci/peg-hs-env.sh {all|cli} <PREFIX>
#
# When <PREFIX> does not hold the revision that scripts/setup-peg-hs.sh pins (the
# cache missed), GHC and cabal are installed with ghcup and peg-hs is built into
# <PREFIX>. The lines for $GITHUB_ENV are written to the standard output: PEG_HS
# for the external CLI, and with `all` also LIBPEGHS for libpeghs.
set -eu

usage() {
    printf 'usage: %s {all|cli} <PREFIX>\n' "$0" >&2
    exit 2
}

[ "$#" -eq 2 ] || usage
mode=$1
prefix=$2
case "$mode" in all | cli) ;; *) usage ;; esac
case "$prefix" in /*) ;; *) usage ;; esac

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
rev=$(sed -n 's/^peg_hs_rev=//p' "$root/scripts/setup-peg-hs.sh")
[ -n "$rev" ] || {
    printf '%s: no peg_hs_rev in scripts/setup-peg-hs.sh\n' "$0" >&2
    exit 1
}

if [ "$(cat "$prefix/REVISION" 2>/dev/null || true)" != "$rev" ]; then
    rm -rf "$prefix"
    # The versions follow the cabal.project of the pinned peg-hs.
    toolchain=${GHCUP_INSTALL_BASE_PREFIX:-$HOME/toolchain}
    GHCUP_INSTALL_BASE_PREFIX=$toolchain ghcup install ghc 9.10.3 --set >&2
    GHCUP_INSTALL_BASE_PREFIX=$toolchain ghcup install cabal 3.16.1.0 --set >&2
    "$toolchain/.ghcup/bin/cabal" update >&2
    PATH="$toolchain/.ghcup/bin:$PATH" CABAL="$toolchain/.ghcup/bin/cabal" \
        sh "$root/scripts/setup-peg-hs.sh" "$prefix" >&2
fi

[ -x "$prefix/bin/peg-hs" ] || {
    printf '%s: %s/bin/peg-hs is missing\n' "$0" "$prefix" >&2
    exit 1
}
printf 'PEG_HS=%s\n' "$prefix/bin/peg-hs"
if [ "$mode" = all ]; then
    lib=$prefix/lib/shared/libpeghs.so
    [ -f "$lib" ] || lib=$prefix/lib/shared/libpeghs.dylib
    [ -f "$lib" ] || {
        printf '%s: no libpeghs under %s/lib/shared\n' "$0" "$prefix" >&2
        exit 1
    }
    printf 'LIBPEGHS=%s\n' "$lib"
fi
