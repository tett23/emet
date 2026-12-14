#!/bin/sh
# docs/adr/0029-untrusted-input-fuzzing-and-ci.md:
# Run one fuzz target with shared resource limits and target dictionary.
# Usage: sh fuzz/run.sh [--seeds] <target> <seconds>
set -eu

usage() {
    echo "usage: fuzz/run.sh [--seeds] <target> <seconds>" >&2
    exit 2
}

seeds=0
if [ "${1-}" = "--seeds" ]; then
    seeds=1
    shift
fi

[ "$#" -eq 2 ] || usage
target=$1
seconds=$2

case $target in
    '' | */* | *\\* | *[!A-Za-z0-9_]*) usage ;;
esac

case $seconds in
    '' | *[!0-9]*) usage ;;
esac
if [ "$seconds" -lt 1 ]; then
    echo "fuzz/run.sh: <seconds> must be >= 1 (got $seconds)" >&2
    exit 2
fi

case $target in
    syntax_fmt | manifest_toml | module_root)
        dict=dict/syntax.dict
        ;;
    cbor_decode | json_decode | peg_payload | lsp_protocol | embed_cabi | cst_fmt)
        dict=dict/json_cbor.dict
        ;;
    mcor_decode)
        dict=dict/mcor.dict
        ;;
    x509_der_pem | tls_record)
        dict=dict/tls_x509.dict
        ;;
    dns_decode | crypto_and_os)
        dict=
        ;;
    *)
        echo "fuzz/run.sh: unknown target '$target'" >&2
        exit 2
        ;;
esac

fuzz_dir=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
cd "$fuzz_dir"

set --
if [ "$seeds" -eq 1 ]; then
    seed_dir="seeds/$target"
    if [ ! -d "$seed_dir" ]; then
        echo "fuzz/run.sh: missing seed directory $seed_dir" >&2
        exit 1
    fi
    has_seed=0
    for f in "$seed_dir"/*; do
        if [ -f "$f" ]; then
            has_seed=1
            break
        fi
    done
    if [ "$has_seed" -eq 0 ]; then
        echo "fuzz/run.sh: empty seed directory $seed_dir" >&2
        exit 1
    fi
    set -- "$seed_dir"
fi

mkdir -p "corpus/$target"
if [ -n "$dict" ] && [ -f "$dict" ]; then
    set -- "$@" -- "-dict=$dict"
else
    set -- "$@" --
fi

# The GHC runtime in libpeghs keeps allocations until exit (Emet ADR 0070).
LSAN_OPTIONS="suppressions=$fuzz_dir/lsan-ghc-rts.supp${LSAN_OPTIONS:+:$LSAN_OPTIONS}"
export LSAN_OPTIONS
nightly=$(tr -d '[:space:]' < nightly.txt)
exec cargo +"$nightly" fuzz run "$target" "corpus/$target" "$@" \
    "-max_total_time=$seconds" -max_len=20000 \
    -timeout=10 -rss_limit_mb=2048 -malloc_limit_mb=256
