#!/bin/sh
# Tests of scripts/ci/classify-changes.sh.
set -eu

script=$(CDPATH= cd -- "$(dirname "$0")" && pwd)/classify-changes.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-classify.XXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"
git init -q -b main
git config user.name 'emet CI test'
git config user.email 'ci@example.invalid'
git config commit.gpgsign false
git config core.hooksPath /dev/null

commit() {
  git add -A
  git commit -qm "$1"
}

check() {
  label=$1
  expected=$2
  shift 2
  result=$(bash "$script" "$@")
  want="docs_only=$expected"
  if [ "$result" != "$want" ]; then
    printf '%s: expected %s, got %s\n' "$label" "$want" "$result" >&2
    exit 1
  fi
}

mkdir -p docs/adr docs/research src tests/fixtures
printf 'source\n' > src/main.rs
printf 'fixture\n' > tests/fixtures/sample.emet
commit initial
root=$(git rev-parse HEAD)

printf 'readme\n' > README.md
printf 'readme ja\n' > README.ja.md
printf 'adr\n' > docs/adr/0001-example.md
note=$(printf 'docs/research/調査\n2026.md')
printf 'research\n' > "$note"
commit docs
docs=$(git rev-parse HEAD)
check 'documents and newline in path' true "$root" "$docs"
check 'missing comparison' false missing "$docs"
check 'initial push' false 0000000000000000000000000000000000000000 "$docs"
check 'empty comparison' false "$docs" "$docs"

git mv "$note" docs/research/renamed.md
commit 'rename research'
check 'document rename' true HEAD^ HEAD

printf 'mixed\n' >> src/main.rs
commit 'source change'
check 'source change' false HEAD^ HEAD

mkdir -p examples/tests
printf 'example\n' > examples/tests/Double.emet
commit 'runnable Emet example'
check 'example is a test input' false HEAD^ HEAD

printf 'Double.emet\tdouble/zero\n' > examples/tests/inventory.tsv
commit 'example inventory'
check 'example inventory is a test input' false HEAD^ HEAD

printf 'workflow\n' > workflow.yml
commit 'non-doc root file'
check 'non-doc root file' false HEAD^ HEAD

printf 'all classify-changes tests passed\n'
