#!/bin/sh
# Tests of scripts/ci/check-docs-links.sh.
set -eu

script=$(CDPATH= cd -- "$(dirname "$0")" && pwd)/check-docs-links.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-docs-links.XXXXXX")
trap 'rm -rf "$work"' EXIT

repo="$work/repo"
mkdir -p "$repo/docs/research"
git -C "$repo" init -q -b main
git -C "$repo" config user.name test
git -C "$repo" config user.email test@example.com
git -C "$repo" config commit.gpgsign false
printf '# Target\n' > "$repo/docs/research/target.md"
printf '[ok](docs/research/target.md#target) and [ext](https://example.com)\n' > "$repo/README.md"
git -C "$repo" add .
git -C "$repo" commit -qm "Initial"

EMET_DOCS_ROOT="$repo" sh "$script"

printf '[broken](docs/research/missing.md)\n' >> "$repo/README.md"
if EMET_DOCS_ROOT="$repo" sh "$script" 2>/dev/null; then
  printf 'FAIL: broken link was not rejected\n' >&2
  exit 1
fi

printf 'all check-docs-links tests passed\n'
