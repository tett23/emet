#!/bin/sh
set -eu

repo_root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
cd "$repo_root"

peg_hs=${PEG_HS:-peg-hs}
if ! command -v "$peg_hs" >/dev/null 2>&1; then
    printf '%s: peg-hs not found (set PEG_HS or add peg-hs to PATH)\n' "$0" >&2
    exit 1
fi

grammar=grammar/Emet.hpeg
textmate_out=editors/textmate/emet.tmLanguage.json
treesitter_out=editors/tree-sitter-emet

work=$(mktemp -d "${TMPDIR:-/tmp}/emet-gen-highlight.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

"$peg_hs" highlight --format textmate --name emet -o "$work/emet.tmLanguage.json" "$grammar"
"$peg_hs" highlight --format tree-sitter --name emet -o "$work/tree-sitter-emet" "$grammar"

mkdir -p "$(dirname "$textmate_out")"
cp "$work/emet.tmLanguage.json" "$textmate_out"
rm -rf "$treesitter_out"
mkdir -p "$(dirname "$treesitter_out")"
cp -RP "$work/tree-sitter-emet" "$treesitter_out"
