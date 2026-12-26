# Analyze the fixed six Emet ADR 0177 A2 measurements (Emet ADR 0179).
# Input: case, route, phase, group, side, run, seconds, instructions (TSV).
BEGIN {
    FS = "\t"
    OFS = "\t"
    print "case", "route", "before", "after", "change_pct", "noise_pct", "limit_pct", "before_s", "after_s", "result" > summary
    printf "" > failures
    close(failures)
}
NR == 1 {next}
{
    if (NF != 8 || $1 !~ /^(loop|list|sort|map)$/ || $2 !~ /^(eval|native)$/ ||
        ($2 == "native" && $1 != "loop" && $1 != "list") ||
        $3 !~ /^(noise|compare)$/ || $4 !~ /^[0-5]$/ || $5 !~ /^[ab]$/ ||
        $6 !~ /^([1-9]|10|11)$/ || $7 !~ /^[0-9]+(\.[0-9]+)?$/ ||
        $8 !~ /^[0-9]+$/ || $8 + 0 <= 0 ||
        ($3 == "noise" && $4 == 0) || ($3 == "compare" && $4 != 0)) {
        invalid = 1
        next
    }
    key = $1 SUBSEP $2 SUBSEP $3 SUBSEP $4 SUBSEP $5
    if (seen[key SUBSEP $6]++) invalid = 1
    n[key]++
    ins[key SUBSEP $6] = $8 + 0
    seconds[key SUBSEP $6] = $7 + 0
}
function median(key, source,    i, j, value, sorted) {
    delete sorted
    for (i = 1; i <= 11; i++) {
        value = source[key SUBSEP i]
        j = i
        while (j > 1 && sorted[j - 1] > value) {
            sorted[j] = sorted[j - 1]
            j--
        }
        sorted[j] = value
    }
    return sorted[6]
}
function group_key(case_name, route, phase, group, side) {
    return case_name SUBSEP route SUBSEP phase SUBSEP group SUBSEP side
}
function reject(message) {
    print message >> failures
    rejected++
}
END {
    if (invalid) reject("Emet ADR 0177 A2: 計測値の形式が不正")
    for (c = 1; c <= 4; c++) {
        case_name = (c == 1 ? "loop" : c == 2 ? "list" : c == 3 ? "sort" : "map")
        for (r = 1; r <= 2; r++) {
            route = (r == 1 ? "eval" : "native")
            if (route == "native" && c > 2) continue
            missing = 0
            noise = 0
            for (g = 1; g <= 5; g++) {
                a = group_key(case_name, route, "noise", g, "a")
                b = group_key(case_name, route, "noise", g, "b")
                if (n[a] != 11 || n[b] != 11) missing = 1
                else {
                    ma = median(a, ins)
                    mb = median(b, ins)
                    ratio = 100 * (ma > mb ? ma - mb : mb - ma) / ma
                    if (ratio > noise) noise = ratio
                }
            }
            a = group_key(case_name, route, "compare", 0, "a")
            b = group_key(case_name, route, "compare", 0, "b")
            if (n[a] != 11 || n[b] != 11) missing = 1
            if (missing) {
                reject("Emet ADR 0177 A2 " case_name "/" route ": 11 回ずつの計測値が不足または重複")
                print case_name, route, "", "", "", "", "", "", "", "unmeasured" >> summary
                continue
            }
            before = median(a, ins)
            after = median(b, ins)
            before_s = median(a, seconds)
            after_s = median(b, seconds)
            change = 100 * (after - before) / before
            limit = (2 * noise > 3 ? 2 * noise : 3)
            result = "pass"
            if (noise > 5) {
                result = "inconclusive"
                reject(sprintf("Emet ADR 0177 A2 %s/%s: 揺れ %.6f%% > 5%%、未判定", case_name, route, noise))
            } else if (change > limit) {
                result = "fail"
                reject(sprintf("Emet ADR 0177 A2 %s/%s: 命令数の増加 %.6f%% > 許容幅 %.6f%%", case_name, route, change, limit))
            }
            printf "%s\t%s\t%.0f\t%.0f\t%.6f\t%.6f\t%.6f\t%.6f\t%.6f\t%s\n", \
                case_name, route, before, after, change, noise, limit, before_s, after_s, result >> summary
        }
    }
    close(summary)
    close(failures)
    if (rejected) exit 1
}
