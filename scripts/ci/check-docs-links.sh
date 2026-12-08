#!/bin/sh
# Verify that local relative Markdown links in tracked documentation resolve to existing files.
set -eu

repo_root=${EMET_DOCS_ROOT:-$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)}
cd "$repo_root"

target_files=$(git ls-files -- 'README' 'README.*' 'CONTRIBUTING' 'CONTRIBUTING.*' 'docs/*.md' 2>/dev/null || true)
if [ -z "$target_files" ]; then
  exit 0
fi

status=0
while IFS= read -r f; do
  [ -z "$f" ] && continue
  [ -f "$f" ] || continue
  dir=$(dirname "$f")
  # Strip fenced code blocks and inline code spans before extracting Markdown links.
  links=$(awk '
    /^```/ { in_fence = !in_fence; next }
    in_fence { next }
    {
      gsub(/`[^`]*`/, "")
      print
    }
  ' "$f" | grep -oE '\]\([^)]+\)' | sed -E 's/^\]\(//; s/\)$//' || true)

  for raw in $links; do
    case "$raw" in
      http://* | https://* | mailto:* | \#* | "") continue ;;
    esac
    path=${raw%%#*}
    [ -z "$path" ] && continue
    if [ ! -e "$dir/$path" ]; then
      printf 'check-docs-links: %s: broken link target %s\n' "$f" "$raw" >&2
      status=1
    fi
  done
done <<EOF
$target_files
EOF

exit "$status"
