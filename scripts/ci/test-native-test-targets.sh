#!/bin/sh
# Check the dispatch and failure paths without building Rust targets.
# Pass two Cargo JSONL files to compare executable inventories instead:
#   cargo test --locked --all-targets --no-run --message-format=json > all.jsonl
#   cargo test --locked --lib --bins --examples --benches --no-run --message-format=json > unit.jsonl
#   sh scripts/ci/test-native-test-targets.sh all.jsonl unit.jsonl
set -eu

script=$(CDPATH= cd -- "$(dirname "$0")" && pwd)/native-test-targets.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/emet-native-tests.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM

test_artifacts() {
  jq -ers '
    if any(.[]; .reason == "build-finished" and .success == true) then
      .[] | select(.reason == "compiler-artifact" and .profile.test and .executable != null)
      | [(.target.kind | join(",")), .target.name] | @tsv
    else
      error("expected Cargo JSONL from a successful build")
    end
  ' "$1"
}

if [ "$#" -eq 2 ]; then
  test_artifacts "$1" > "$work/all"
  test_artifacts "$2" > "$work/unit"
  for shard in 0 1 wasi lsp; do
    targets=$(sh "$script" list "$shard")
    if [ -n "$targets" ]; then
      printf '%s\n' "$targets" | awk '{printf "test\t%s\n", $0}'
    fi
  done > "$work/integration"
  LC_ALL=C sort "$work/all" > "$work/expected"
  LC_ALL=C sort "$work/unit" "$work/integration" > "$work/actual"
  diff -u "$work/expected" "$work/actual"
  printf 'native executable inventories agree (%s tests)\n' "$(awk 'END { print NR }' "$work/actual")"
  exit 0
fi
[ "$#" -eq 0 ] || {
  printf 'usage: %s [all-targets.jsonl unit-targets.jsonl]\n' "$0" >&2
  exit 2
}

mkdir -p "$work/bin" "$work/checkout/scripts/ci"
cp "$script" "$work/checkout/scripts/ci/native-test-targets.sh"
script="$work/checkout/scripts/ci/native-test-targets.sh"
weights_file="$work/checkout/scripts/ci/native-test-weights.tsv"
: > "$weights_file"
export TEST_TARGETS="$work/targets"
export TEST_ARGS="$work/args"
export PATH="$work/bin:$PATH"

cat > "$work/bin/cargo" <<'CARGO'
#!/bin/sh
set -eu
case "$*" in
  'metadata --locked --no-deps --format-version 1')
    [ "${MOCK_METADATA_FAIL:-0}" = 0 ] || exit 7
    jq -Rn --arg root "$PWD" '
      [inputs | {kind: ["test"], name: .}] as $targets
      | {workspace_root: $root, packages: [
          {name: "emet", manifest_path: ($root + "/Cargo.toml"),
            targets: ($targets + [{kind: ["lib"], name: "emet"}])},
          {name: "dep", manifest_path: ($root + "/dep/Cargo.toml"),
            targets: [{kind: ["test"], name: "not_a_root_target"}]}
        ]}
    ' < "$TEST_TARGETS"
    ;;
  'test --locked --test '*)
    printf '%s\n' "$@" >> "$TEST_ARGS"
    exit "${MOCK_TEST_FAIL:-0}"
    ;;
  *) exit 64 ;;
esac
CARGO
chmod +x "$work/bin/cargo"

list() {
  sh "$script" list "$1"
}

run_fails() {
  if sh "$script" run "$1" > "$work/output" 2> "$work/errors"; then
    printf 'expected native test shard %s to fail\n' "$1" >&2
    exit 1
  fi
}

printf '%s\n' adr0040 zeta adr0037 alpha adr0041 adr0039 adr0030 gamma adr0038 > "$TEST_TARGETS"
test "$(list 0)" = "$(printf '%s\n' alpha zeta)"
test "$(list 1)" = gamma
test "$(list lsp)" = adr0030
test "$(list wasi)" = "$(printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041)"
sh "$script" run 0
test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --test alpha --test zeta)"

printf '%s\n' aardvark >> "$TEST_TARGETS"
test "$(list 0)" = "$(printf '%s\n' aardvark gamma)"
test "$(list 1)" = "$(printf '%s\n' alpha zeta)"

adr0058_i1_i2_weighted_partition() {
  printf '%s\t%s\n' alpha 9 gamma 3 zeta 1 adr0030 1000 removed_target 1000 > "$weights_file"
  test "$(list 0)" = alpha
  test "$(list 1)" = "$(printf '%s\n' aardvark gamma zeta)"

  printf '%s\n' adr0038 alpha adr0041 aardvark adr0037 adr0030 zeta adr0039 adr0040 gamma > "$TEST_TARGETS"
  test "$(list 0)" = alpha
  test "$(list 1)" = "$(printf '%s\n' aardvark gamma zeta)"

  printf '%s\t%s\n' alpha 1 alpha 2 >> "$weights_file"
  run_fails 0
  grep -F 'duplicate native test weight: alpha' "$work/errors" > /dev/null
  for invalid_weight in 0 -1 1.5 invalid; do
    printf '%s\t%s\n' alpha "$invalid_weight" > "$weights_file"
    run_fails 0
    grep -F 'invalid native test weight row' "$work/errors" > /dev/null
  done
  : > "$weights_file"
}

adr0058_i3_dedicated_targets() {
  printf '%s\t%s\n' adr0037 1000 adr0030 1000 > "$weights_file"
  test "$(list lsp)" = adr0030
  test "$(list wasi)" = "$(printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041)"
  test "$(list 0)" = "$(printf '%s\n' aardvark gamma)"
  test "$(list 1)" = "$(printf '%s\n' alpha zeta)"
  : > "$weights_file"
}

adr0058_i1_i2_weighted_partition
adr0058_i3_dedicated_targets

MOCK_TEST_FAIL=9 run_fails 0
MOCK_METADATA_FAIL=1 run_fails 0
run_fails bogus

printf '%s\n' adr0030 adr0037 adr0038 adr0039 adr0040 adr0041 > "$TEST_TARGETS"
: > "$TEST_ARGS"
sh "$script" run 0
sh "$script" run 1
test ! -s "$TEST_ARGS"

printf '%s\n' adr0037 >> "$TEST_TARGETS"
run_fails lsp
grep -F 'duplicate target: adr0037' "$work/errors" > /dev/null
printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 > "$TEST_TARGETS"
run_fails wasi
grep -F 'missing required target: adr0030' "$work/errors" > /dev/null

printf 'native test partition checks passed\n'
