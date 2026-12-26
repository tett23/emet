#!/bin/sh
# Record the six Emet ADR 0177 A2 instruction comparisons on one macOS runner.
# Usage: sh scripts/bench/adr0179-a2.sh BEFORE_DIR AFTER_DIR FIXTURES OUTPUT_DIR
set -eu

[ "$#" -eq 4 ] || { echo 'usage: adr0179-a2.sh BEFORE_DIR AFTER_DIR FIXTURES OUTPUT_DIR' >&2; exit 2; }
[ "$(uname -s)" = Darwin ] || { echo 'adr0179-a2: macOS is required' >&2; exit 2; }
before_dir=$1 after_dir=$2 fixtures=$3 output_dir=$4
mkdir -p "$output_dir"
samples=$output_dir/samples.tsv
printf 'case\troute\tphase\tgroup\tside\trun\tseconds\tinstructions\n' > "$samples"

for case_name in loop list sort map; do
    [ -f "$fixtures/$case_name.emet" ] || { echo "missing fixture: $case_name" >&2; exit 1; }
    for version_dir in "$before_dir" "$after_dir"; do
        [ -x "$version_dir/a6run" ] || { echo "missing evaluator: $version_dir/a6run" >&2; exit 1; }
        if [ "$case_name" = loop ] || [ "$case_name" = list ]; then
            [ -x "$version_dir/$case_name.native" ] || { echo "missing native executable: $version_dir/$case_name.native" >&2; exit 1; }
        fi
    done
done

sample() {
    case_name=$1 route=$2 phase=$3 group=$4 side=$5 run=$6 version_dir=$7
    if [ "$route" = eval ]; then
        "$version_dir/a6run" "$fixtures/$case_name.emet" > "$output_dir/sample.out"
        seconds=$(awk 'NR == 1 {print $1}' "$output_dir/sample.out")
        instructions=$(awk 'NR == 1 {print $2}' "$output_dir/sample.out")
        cut -d ' ' -f 3- "$output_dir/sample.out" > "$output_dir/value.out"
    else
        /usr/bin/time -l "$version_dir/$case_name.native" > "$output_dir/value.out" 2> "$output_dir/time.err"
        seconds=$(awk '$2 == "real" {print $1; exit}' "$output_dir/time.err")
        instructions=$(awk '$2 == "instructions" && $3 == "retired" {print $1; exit}' "$output_dir/time.err")
    fi
    printf '%s %s\n' "$seconds" "$instructions" | awk '
      NR == 1 && $1 ~ /^[0-9]+(\.[0-9]+)?$/ && $2 ~ /^[0-9]+$/ && $2 + 0 > 0 {ok = 1}
      END {exit !ok}' || { echo "invalid measurement: $case_name $route $phase $group $side $run" >&2; exit 1; }
    value_ref=$output_dir/value-$case_name-$route.ref
    if [ -f "$value_ref" ]; then
        cmp -s "$value_ref" "$output_dir/value.out" || { echo "value changed: $case_name $route $phase $group $side $run" >&2; exit 1; }
    else
        cp "$output_dir/value.out" "$value_ref"
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$case_name" "$route" "$phase" "$group" "$side" "$run" "$seconds" "$instructions" >> "$samples"
}

for case_name in loop list sort map; do
    for route in eval native; do
        if [ "$route" = native ] && [ "$case_name" != loop ] && [ "$case_name" != list ]; then
            continue
        fi
        group=1
        while [ "$group" -le 5 ]; do
            run=1
            while [ "$run" -le 11 ]; do
                sample "$case_name" "$route" noise "$group" a "$run" "$before_dir"
                sample "$case_name" "$route" noise "$group" b "$run" "$before_dir"
                run=$((run + 1))
            done
            group=$((group + 1))
        done
        run=1
        while [ "$run" -le 11 ]; do
            sample "$case_name" "$route" compare 0 a "$run" "$before_dir"
            sample "$case_name" "$route" compare 0 b "$run" "$after_dir"
            run=$((run + 1))
        done
    done
done

awk -v failures="$output_dir/failures.txt" -v summary="$output_dir/summary.tsv" \
    -f "$(dirname "$0")/adr0179-analyze.awk" "$samples"
