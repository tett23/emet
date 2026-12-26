#!/bin/sh
# Check the one-off benchmark and isolated issue reporter (Emet ADR 0179 I1, I3, I4).
set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
workflow=$root/.github/workflows/adr0177-comparison.yml
yq=${YQ:-yq}

[ "$("$yq" '.on | keys | join(",")' "$workflow")" = workflow_dispatch ]
[ "$("$yq" '.on.workflow_dispatch.inputs.before_sha.default' "$workflow")" = 2815a9e44e462f73a5f7104573fb71adf1ec9137 ]
[ "$("$yq" '.on.workflow_dispatch.inputs.after_sha.default' "$workflow")" = 8b2cac6ac7d2ea90b4edeb7797d1eb782c590b64 ]
[ "$("$yq" '.jobs.measure.runs-on' "$workflow")" = macos-15 ]
[ "$("$yq" '.jobs.measure.permissions | to_entries | map(.key + "=" + .value) | join(",")' "$workflow")" = contents=read ]
[ "$("$yq" '.jobs.report.permissions | to_entries | sort_by(.key) | map(.key + "=" + .value) | join(",")' "$workflow")" = 'contents=read,issues=write' ]
[ "$("$yq" '.jobs.report.if' "$workflow")" = '${{ always() && !cancelled() }}' ]
[ "$("$yq" '.jobs.report.needs' "$workflow")" = measure ]
[ "$("$yq" '.jobs.measure.steps[] | select(.id == "cache-peg-hs") | .uses' "$workflow")" = 'actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9' ]
[ "$("$yq" '.jobs.measure.steps[] | select(.name == "Install ghcup on peg-hs cache miss") | .if' "$workflow")" = "steps.cache-peg-hs.outputs.cache-hit != 'true'" ]
"$yq" '.jobs.measure.steps[] | select(.name == "Install ghcup on peg-hs cache miss") | .run' "$workflow" |
    grep -qF 'BOOTSTRAP_HASKELL_NONINTERACTIVE=1 BOOTSTRAP_HASKELL_MINIMAL=1 sh'
"$yq" '.jobs.measure.steps[] | select(.name == "Install ghcup on peg-hs cache miss") | .run' "$workflow" |
    grep -qF 'echo "$HOME/.ghcup/bin" >> "$GITHUB_PATH"'

checkouts='.jobs.report.steps[] | select(.uses != null and (.uses | test("^actions/checkout@")))'
[ "$("$yq" "[$checkouts] | length" "$workflow")" = 1 ]
[ "$("$yq" "$checkouts | .with.repository" "$workflow")" = tett23/dotfiles ]
[ "$("$yq" "$checkouts | .with.ref" "$workflow")" = 2bc52d88df74860db527b4cfb72a0356d15704e6 ]
[ "$("$yq" "$checkouts | .with.persist-credentials" "$workflow")" = false ]
[ "$("$yq" '[.jobs.report.steps[] | select(.uses != null and (.uses | test("^actions/download-artifact@")))] | length' "$workflow")" = 1 ]
"$yq" '.jobs.report.steps[] | select(.run != null) | .run' "$workflow" |
    grep -qF "report-ci-failure bench 'ADR 0177 A2'"
! "$yq" '.jobs.report.steps[] | select(.run != null) | .run' "$workflow" |
    grep -Eq 'cargo|rustc|a6run|scripts/bench/fixtures'
"$yq" '.jobs.report.steps[] | select(.run != null) | .run' "$workflow" | grep -qF 'exit 1'
printf '%s\n' 'ok: ADR 0179 I1, I3, I4: fixed comparison and isolated reporter'
