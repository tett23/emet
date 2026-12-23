#!/bin/sh
# Install the wasmtime that runs the Wasm tests in CI (Emet ADR 0157 and 0162).
# usage: install-wasmtime.sh DIR
# Prints the path of the executable. An archive with another SHA-256 is not extracted.
set -eu

version=50.0.1
sha256=685466455dd42a14774a86c36c8f2e45cbb9bd6d92a850139315df60a75498a5

[ "$#" -eq 1 ] || {
    printf 'usage: %s DIR\n' "$0" >&2
    exit 2
}
dir=$1
name=wasmtime-v$version-x86_64-linux
url=https://github.com/bytecodealliance/wasmtime/releases/download/v$version/$name.tar.xz

mkdir -p "$dir"
work=$(mktemp -d "$dir/download.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM
curl --fail --location --silent --show-error --retry 3 --output "$work/$name.tar.xz" "$url"
printf '%s  %s\n' "$sha256" "$work/$name.tar.xz" | sha256sum --check --strict - >&2
tar -xJf "$work/$name.tar.xz" -C "$work"
mv "$work/$name/wasmtime" "$dir/wasmtime"
printf '%s\n' "$dir/wasmtime"
