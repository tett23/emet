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

case "$(uname -s)" in
    MINGW* | MSYS* | CYGWIN*)
        is_windows=1
        exe_ext=.exe
        ;;
    *)
        is_windows=0
        exe_ext=
        ;;
esac

if [ "$(cat "$prefix/REVISION" 2>/dev/null || true)" != "$rev" ]; then
    rm -rf "$prefix"
    # The versions follow the cabal.project of the pinned peg-hs.
    if [ "$is_windows" -eq 1 ]; then
        if ! command -v ghcup >/dev/null 2>&1 && [ -d /c/ghcup/bin ]; then
            PATH="/c/ghcup/bin:$PATH"
        fi
        ghcup install ghc 9.10.3 --set >&2
        ghcup install cabal 3.16.1.0 --set >&2
        ghcup_bin=$(cygpath -u "$(ghcup whereis basedir)/bin" 2>/dev/null || printf '/c/ghcup/bin')
        PATH="$ghcup_bin:$PATH"
        cabal update >&2
        PATH="$PATH" CABAL=cabal EMET_PEG_HS_CLI_ONLY=1 \
            sh "$root/scripts/setup-peg-hs.sh" "$prefix" >&2
    else
        toolchain=${GHCUP_INSTALL_BASE_PREFIX:-$HOME/toolchain}
        GHCUP_INSTALL_BASE_PREFIX=$toolchain ghcup install ghc 9.10.3 --set >&2
        GHCUP_INSTALL_BASE_PREFIX=$toolchain ghcup install cabal 3.16.1.0 --set >&2
        "$toolchain/.ghcup/bin/cabal" update >&2
        cli_only=0
        if [ "$mode" = cli ]; then
            cli_only=1
        fi
        PATH="$toolchain/.ghcup/bin:$PATH" CABAL="$toolchain/.ghcup/bin/cabal" \
            EMET_PEG_HS_CLI_ONLY="$cli_only" sh "$root/scripts/setup-peg-hs.sh" "$prefix" >&2
    fi
fi

bin="$prefix/bin/peg-hs$exe_ext"
[ -f "$bin" ] && { [ "$is_windows" -eq 1 ] || [ -x "$bin" ]; } || {
    printf '%s: %s is missing\n' "$0" "$bin" >&2
    exit 1
}
if [ "$is_windows" -eq 1 ] && command -v cygpath >/dev/null 2>&1; then
    printf 'PEG_HS=%s\n' "$(cygpath -m "$bin")"
else
    printf 'PEG_HS=%s\n' "$bin"
fi
if [ "$mode" = all ]; then
    lib=$prefix/lib/shared/libpeghs.so
    [ -f "$lib" ] || lib=$prefix/lib/shared/libpeghs.dylib
    [ -f "$lib" ] || {
        printf '%s: no libpeghs under %s/lib/shared\n' "$0" "$prefix" >&2
        exit 1
    }
    printf 'LIBPEGHS=%s\n' "$lib"
fi
