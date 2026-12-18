#!/bin/sh
set -eu

peg_hs_url=https://github.com/tett23/peg-hs.git
peg_hs_rev=15f8709aed4616c6bd5f67639d371250540cf0a8
cabal=${CABAL:-cabal}

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    printf 'usage: %s <PREFIX>\n' "$0" >&2
    exit 2
fi

case "$1" in
    /*) prefix=$1 ;;
    *) prefix=$PWD/$1 ;;
esac

if [ -e "$prefix" ] || [ -L "$prefix" ]; then
    printf '%s: prefix already exists: %s\n' "$0" "$prefix" >&2
    exit 1
fi

# The upstream library build expects paths without whitespace.
work=$(mktemp -d /tmp/emet-peg-hs.XXXXXX)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

source=$work/src
stage=$work/out
git init --quiet "$source"
git -C "$source" fetch --quiet --depth=1 "$peg_hs_url" "$peg_hs_rev"
git -C "$source" checkout --quiet --detach FETCH_HEAD
actual_rev=$(git -C "$source" rev-parse HEAD)
if [ "$actual_rev" != "$peg_hs_rev" ]; then
    printf '%s: expected revision %s, got %s\n' "$0" "$peg_hs_rev" "$actual_rev" >&2
    exit 1
fi

(
    cd "$source"
    "$cabal" build exe:peg-hs
    executable=$("$cabal" list-bin exe:peg-hs)
    CABAL="$cabal" sh scripts/build-peghs.sh "$stage"
    mkdir "$stage/bin"
    cp "$executable" "$stage/bin/peg-hs"
)

mkdir -p "$(dirname "$prefix")"
# Reserve the final directory with mkdir so concurrent installations cannot overwrite it.
mkdir "$prefix"
cp -RP "$stage/." "$prefix/"
printf '%s\n' "$actual_rev" > "$prefix/REVISION"
printf 'Installed peg-hs %s in %s\n' "$actual_rev" "$prefix"
