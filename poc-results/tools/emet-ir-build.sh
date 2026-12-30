#!/bin/sh
# emet-ir-build.sh NAME : builds the archive and emet-replay of emet-ir-poc, and keeps them as NAME
cd /private/tmp/claude-clones/emet-ir-poc; O=/private/tmp/claude-clones/ps-logs/emet-ir; mkdir -p $O
CARGO_INCREMENTAL=1 cargo build --release --locked --lib --bin emet-replay --bin emet > $O/build-$1.log 2>&1; r=$?
[ $r = 0 ] && cp -c target/release/emet-replay $O/replay-$1 && cp -c target/release/emet $O/emet-$1 && cp -c target/release/libemet.a $O/libemet-$1.a
grep -E '^(error|warning)' -A12 $O/build-$1.log | cut -c1-170 | head -80; tail -1 $O/build-$1.log; date
