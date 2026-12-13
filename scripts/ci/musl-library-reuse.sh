#!/bin/sh
# Check that the musl tests reuse the Emet library built for the binary (Emet ADR 0065 I9).
# usage: musl-library-reuse.sh CARGO_JSONL
#   CARGO_JSONL is the `--message-format=json` output of the test command.
set -eu

adr0065_i9_musl_library_reuse() {
    jq -ers '
        def emet_library:
            .reason == "compiler-artifact"
            and .target.name == "emet"
            and (.target.kind | any(. == "lib" or . == "rlib" or . == "staticlib" or . == "cdylib"))
            and (.profile.test | not);
        if any(.[]; .reason == "build-finished" and .success == true) | not then
            error("expected Cargo JSONL from a successful build")
        elif [.[] | select(emet_library)] | length == 0 then
            error("the Emet library artifact is missing")
        elif any(.[]; emet_library and .fresh != true) then
            error("the tests rebuilt the Emet library")
        else
            "the tests reuse the Emet library"
        end
    ' "$1"
}

[ "$#" -eq 1 ] || {
    printf 'usage: %s CARGO_JSONL\n' "$0" >&2
    exit 2
}
adr0065_i9_musl_library_reuse "$1"
