#!/bin/sh
# Check the workflow that reports failed scheduled and manual runs in
# ci-failure issues (Emet ADR 0083 and 0178). Needs mikefarah yq v4.
# Each "must fail" case edits a copy of .github/workflows in a temporary
# directory and checks that the invariant then fails.
set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
yq=${YQ:-yq}
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-ci-failure.XXXXXX")
trap 'rm -rf "$work"' EXIT

expected_if="\${{ (github.event.workflow_run.event == 'schedule' || github.event.workflow_run.event == 'workflow_dispatch') && github.event.workflow_run.head_branch == 'main' && github.event.workflow_run.conclusion != 'cancelled' }}"
report_steps='.jobs[].steps[] | select(.run != null and (.run | test("report-ci-failure")))'
checkout_steps='.jobs[].steps[] | select(.uses != null and (.uses | test("^actions/checkout@")))'

squeeze() {
  tr '\n' ' ' | tr -s ' ' | sed 's/^ //; s/ $//'
}

# I1: watch every scheduled workflow plus the manually started full CI.
check_i1() {
  dir=$1
  scheduled=$({
    for f in "$dir"/*.yml; do
      "$yq" 'select(.on.schedule != null) | .name' "$f"
    done
    printf '%s\n' CI
  } | sort)
  watched=$("$yq" '.on.workflow_run.workflows[]' "$dir/ci-failure.yml" | sort)
  [ -n "$scheduled" ] && [ "$scheduled" = "$watched" ] &&
    [ "$("$yq" '.on.workflow_run.types | join(",")' "$dir/ci-failure.yml")" = completed ]
}

# I2: one job, with exactly these permissions and the start condition.
check_i2() {
  f=$1/ci-failure.yml
  [ "$("$yq" '.jobs | length' "$f")" = 1 ] || return 1
  perms=$("$yq" '.jobs[].permissions | to_entries | sort_by(.key) | map(.key + "=" + .value) | join(",")' "$f")
  [ "$perms" = 'actions=read,contents=read,issues=write' ] || return 1
  [ "$("$yq" '.jobs[].if' "$f" | squeeze)" = "$expected_if" ] || return 1
  [ "$("$yq" '.permissions // {} | to_entries | length' "$f")" = 0 ]
}

# I3: one checkout, of tett23/dotfiles at a 40-hex commit, without
# credentials; no step runs cargo.
check_i3() {
  f=$1/ci-failure.yml
  [ "$("$yq" "[$checkout_steps] | length" "$f")" = 1 ] || return 1
  [ "$("$yq" "$checkout_steps | .with.repository" "$f")" = tett23/dotfiles ] || return 1
  "$yq" "$checkout_steps | .with.ref" "$f" | grep -Eqx '[0-9a-f]{40}' || return 1
  [ "$("$yq" "$checkout_steps | .with.persist-credentials" "$f")" = false ] || return 1
  ! "$yq" '.jobs[].steps[] | select(.run != null) | .run' "$f" | grep -q cargo
}

# kind_for <dir> <workflow name>: the kind the report step for that
# workflow passes, after checking the step's condition and run ID.
kind_for() {
  f=$1/ci-failure.yml
  cond="\${{ github.event.workflow_run.name == '$2' }}"
  step="$report_steps | select(.if == \"$cond\")"
  [ "$("$yq" "[$step] | length" "$f")" = 1 ] || return 1
  [ "$("$yq" "$step | .env.RUN_ID" "$f")" = '${{ github.event.workflow_run.id }}' ] || return 1
  "$yq" "$step | .run" "$f" | squeeze |
    sed -n 's/^sh \.ci-tools\/bin\/report-ci-failure --run "\$RUN_ID" \([a-z]*\)$/\1/p'
}

# I4: four report steps; Scheduled fuzzing passes fuzz, others scheduled.
check_i4() {
  dir=$1
  [ "$("$yq" "[$report_steps] | length" "$dir/ci-failure.yml")" = 4 ] || return 1
  fuzz=$(kind_for "$dir" 'Scheduled fuzzing') || return 1
  formal=$(kind_for "$dir" Formal) || return 1
  budget=$(kind_for "$dir" 'Budget CI') || return 1
  ci=$(kind_for "$dir" CI) || return 1
  [ "$fuzz" = fuzz ] && [ "$formal" = scheduled ] &&
    [ "$budget" = scheduled ] && [ "$ci" = scheduled ]
}

check_dispatch() {
  f=$1/ci.yml
  [ "$("$yq" '.on | has("workflow_dispatch")' "$f")" = true ] || return 1
  run=$("$yq" '.jobs.classify.steps[] | select(.id == "classify") | .run' "$f")
  printf '%s\n' "$run" | grep -Fq "\$EVENT_NAME\" = workflow_dispatch" &&
    printf '%s\n' "$run" | grep -Fq 'docs_only=false'
}

# Emet ADR 0179 I3: besides ci-failure.yml, only the budget and comparison
# report jobs can write issues.
check_i5() {
  dir=$1
  writers=$(for f in "$dir"/*.yml; do
    base=$(basename "$f")
    [ "$base" = ci-failure.yml ] && continue
    [ "$("$yq" '[.permissions, .permissions.issues] | map(select(. == "write-all" or . == "write")) | length' "$f")" = 0 ] ||
      printf '%s:(workflow)\n' "$base"
    "$yq" '.jobs | to_entries | .[] | select(.value.permissions.issues == "write" or .value.permissions == "write-all") | .key' "$f" |
      sed "s|^|$base:|"
  done | sort)
  [ "$writers" = 'adr0177-comparison.yml:report
budget-ci.yml:report' ]
}

failed=0

pass() {
  name=$1
  shift
  if "$@"; then
    printf 'ok: %s\n' "$name"
  else
    printf 'FAIL: %s\n' "$name" >&2
    failed=1
  fi
}

copy() {
  rm -rf "$work/workflows"
  cp -R "$root/.github/workflows" "$work/workflows"
}

# must_fail <name> <check> <edit command...>: the edit breaks the check.
must_fail() {
  name=$1
  check=$2
  shift 2
  copy
  if ! "$@"; then
    printf 'FAIL: %s (the edit failed)\n' "$name" >&2
    failed=1
  elif "$check" "$work/workflows"; then
    printf 'FAIL: %s\n' "$name" >&2
    failed=1
  else
    printf 'ok: %s\n' "$name"
  fi
}

edit() {
  "$yq" -i "$1" "$work/workflows/$2"
}

add_scheduled() {
  printf 'name: Nightly\non:\n  schedule:\n    - cron: "0 0 * * *"\njobs: {}\n' > "$work/workflows/nightly.yml"
}

watched_set() {
  [ "$("$yq" '.on.workflow_run.workflows | sort | join(",")' "$1/ci-failure.yml")" = 'Budget CI,CI,Formal,Scheduled fuzzing' ]
}

formal_kind_is_scheduled() {
  [ "$(kind_for "$1" Formal)" = scheduled ]
}

real=$root/.github/workflows

pass 'ADR 0083 and 0178 I1: the watched workflows are scheduled plus CI' check_i1 "$real"
pass 'ADR 0178 I3: the watched set includes Budget CI and CI' watched_set "$real"
pass 'ADR 0083 I2: the report job has only actions, contents read and issues write, and the start condition' check_i2 "$real"
pass 'ADR 0083 I3: the only checkout is tett23/dotfiles at a 40-hex commit without credentials, and no step runs cargo' check_i3 "$real"
pass 'ADR 0083 and 0178 I4: fuzz passes fuzz and the other workflows scheduled' check_i4 "$real"
pass 'ADR 0083 I4: a Formal run is reported with the kind scheduled' formal_kind_is_scheduled "$real"
pass 'ADR 0178 I3: CI dispatch runs the full job matrix' check_dispatch "$real"
pass 'ADR 0179 I3: only the comparison and budget report jobs can write issues besides ci-failure.yml' check_i5 "$real"

must_fail 'ADR 0083 I1: a new scheduled workflow that is not watched fails' check_i1 add_scheduled
must_fail 'ADR 0083 I2: contents: write on the report job fails' check_i2 edit '.jobs.report.permissions.contents = "write"' ci-failure.yml
must_fail 'ADR 0083 I2: an if without the head_branch condition fails' check_i2 edit ".jobs.report.if = \"\${{ (github.event.workflow_run.event == 'schedule' || github.event.workflow_run.event == 'workflow_dispatch') && github.event.workflow_run.conclusion != 'cancelled' }}\"" ci-failure.yml
must_fail 'ADR 0083 I3: the dotfiles ref master fails' check_i3 edit "($checkout_steps | .with.ref) = \"master\"" ci-failure.yml
must_fail 'ADR 0083 I4: the kind fuzz for Formal fails' check_i4 edit "($report_steps | select(.if | test(\"Formal\")) | .run) = \"sh .ci-tools/bin/report-ci-failure --run \\\"\$RUN_ID\\\" fuzz\"" ci-failure.yml
must_fail 'ADR 0178 I3: a CI without workflow_dispatch fails' check_dispatch edit 'del(.on.workflow_dispatch)' ci.yml
must_fail 'ADR 0178 I3: an unwatched Budget CI fails' check_i1 edit '.on.workflow_run.workflows = ["Scheduled fuzzing", "Formal", "CI"]' ci-failure.yml
must_fail 'ADR 0179 I3: a report-failure job left in formal.yml fails' check_i5 edit '.jobs.report-failure = {"runs-on": "ubuntu-24.04", "permissions": {"contents": "read", "issues": "write"}, "steps": [{"run": "true"}]}' formal.yml
must_fail 'ADR 0179 I3: issues: write on the whole of fuzz-scheduled.yml fails' check_i5 edit '.permissions.issues = "write"' fuzz-scheduled.yml

exit "$failed"
