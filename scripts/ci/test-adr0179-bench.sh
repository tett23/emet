#!/bin/sh
# Check Emet ADR 0179 I2 at the acceptance boundaries without running benchmarks.
set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-adr0179.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM

samples() {
    after=$1 noise=$2
    awk -v after="$after" -v noise="$noise" 'BEGIN {
      print "case\troute\tphase\tgroup\tside\trun\tseconds\tinstructions"
      split("loop list sort map", cases, " ")
      for (c = 1; c <= 4; c++) {
        for (r = 1; r <= (c <= 2 ? 2 : 1); r++) {
          route = (r == 1 ? "eval" : "native")
          for (g = 1; g <= 5; g++) {
            for (i = 1; i <= 11; i++) {
              print cases[c] "\t" route "\tnoise\t" g "\ta\t" i "\t1\t10000"
              count = (c == 1 && r == 1 && g == 1 ? 10000 + noise : 10000)
              print cases[c] "\t" route "\tnoise\t" g "\tb\t" i "\t1\t" count
            }
          }
          for (i = 1; i <= 11; i++) {
            print cases[c] "\t" route "\tcompare\t0\ta\t" i "\t1\t10000"
            count = (c == 1 && r == 1 ? after : 10000)
            print cases[c] "\t" route "\tcompare\t0\tb\t" i "\t1\t" count
          }
        }
      }
    }'
}

judge() {
    awk -v failures="$work/failures" -v summary="$work/summary" \
        -f "$root/scripts/bench/adr0179-analyze.awk" "$work/samples"
}

samples 10300 0 > "$work/samples"
judge
test ! -s "$work/failures"
test "$(wc -l < "$work/summary" | tr -d ' ')" -eq 7
printf '%s\n' 'ok: ADR 0179 I2: increase of exactly 3% passes'

samples 10301 0 > "$work/samples"
if judge; then echo 'expected an overrun' >&2; exit 1; fi
grep -q 'loop/eval: 命令数の増加' "$work/failures"
printf '%s\n' 'ok: ADR 0179 I2: increase over 3% fails'

samples 10000 501 > "$work/samples"
if judge; then echo 'expected an inconclusive result' >&2; exit 1; fi
grep -q 'loop/eval: 揺れ 5.010000% > 5%' "$work/failures"
printf '%s\n' 'ok: ADR 0179 I2: noise over 5% is inconclusive'

samples 10000 0 | sed '$d' > "$work/samples"
if judge; then echo 'expected a missing sample' >&2; exit 1; fi
grep -q 'map/eval: 11 回ずつの計測値が不足' "$work/failures"
printf '%s\n' 'ok: ADR 0179 I2: missing samples are inconclusive'
