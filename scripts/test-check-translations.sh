#!/bin/sh
# Tests of scripts/check-translations.sh.
set -u

script=$(CDPATH= cd -- "$(dirname "$0")" && pwd)/check-translations.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-check-translations.XXXXXX")
trap 'rm -rf "$work"' EXIT INT TERM
failures=0
cases=0

fail() {
  echo "FAIL: $1"
  failures=$((failures + 1))
}

new_repo() {
  repo="$work/$1"
  mkdir -p "$repo"
  git -C "$repo" init -q -b main
  git -C "$repo" config user.name test
  git -C "$repo" config user.email test@example.com
  git -C "$repo" config commit.gpgsign false
  for f in README.md README.ja.md; do
    echo "$f" > "$repo/$f"
  done
  git -C "$repo" add .
  git -C "$repo" commit -q -m "Initial commit"
}

commit_change() {
  for f in "$@"; do
    echo "change" >> "$repo/$f"
  done
  git -C "$repo" add "$@"
  printf '%s\n' "$msg" > "$work/msg"
  git -C "$repo" commit -q --no-verify -F "$work/msg"
}

stage_change() {
  for f in "$@"; do
    echo "change" >> "$repo/$f"
  done
  git -C "$repo" add "$@"
  printf '%s\n' "$msg" > "$work/msg"
}

expect() {
  name=$1
  want=$2
  pattern=$3
  shift 3
  cases=$((cases + 1))
  out=$( (cd "$repo" && "$@") 2>&1)
  got=$?
  if [ "$got" -ne "$want" ]; then
    fail "$name: exit status $got, want $want; output: $out"
    return
  fi
  if [ -n "$pattern" ] && ! printf '%s\n' "$out" | grep -q -- "$pattern"; then
    fail "$name: output does not contain '$pattern': $out"
  fi
  if [ -z "$pattern" ] && [ -n "$out" ]; then
    fail "$name: unexpected output: $out"
  fi
}

new_repo staged-en-only
msg="Change the README"
stage_change README.md
expect "staged: README.md only" 1 "README.md changed without README.ja.md" sh "$script" staged "$work/msg"

new_repo staged-both
stage_change README.md README.ja.md
expect "staged: README.md and README.ja.md" 0 "" sh "$script" staged "$work/msg"

new_repo staged-ja-only
stage_change README.ja.md
expect "staged: README.ja.md only" 0 "" sh "$script" staged "$work/msg"

new_repo staged-trailer
msg="Fix a link

Translation-Unchanged: fix a link"
stage_change README.md
expect "staged: trailer" 0 "" sh "$script" staged "$work/msg"

new_repo staged-empty-reason
msg="Fix a link

Translation-Unchanged:   "
stage_change README.md
expect "staged: empty reason" 1 "README.md changed without README.ja.md" sh "$script" staged "$work/msg"

new_repo range
base=$(git -C "$repo" rev-parse HEAD)
msg="Good change"
commit_change README.md README.ja.md
msg="Bad change"
commit_change README.md
bad=$(git -C "$repo" rev-parse HEAD)
head=$(git -C "$repo" rev-parse HEAD)
expect "range: one bad commit" 1 "$bad: README.md changed without README.ja.md" sh "$script" range "$base" "$head"

new_repo range-root
msg="Bad change"
commit_change README.md
head=$(git -C "$repo" rev-parse HEAD)
expect "range: missing base checks from root" 1 "README.md changed without" sh "$script" range 0000000000000000000000000000000000000000 "$head"

if [ "$failures" -ne 0 ]; then
  echo "$failures of $cases cases failed"
  exit 1
fi
echo "all $cases translation check cases passed"
