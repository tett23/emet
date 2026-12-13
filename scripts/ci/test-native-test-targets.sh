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
  for shard in 0 1 wasi; do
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

mkdir "$work/bin"
export TEST_TARGETS="$work/targets"
export TEST_ARGS="$work/args"
export TEST_RUSTC_ARGS="$work/rustc-args"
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

cat > "$work/bin/rustc" <<'RUSTC'
#!/bin/sh
set -eu
test "$CARGO_MANIFEST_DIR" = "$PWD"
printf '%s\n' "$@" > "$TEST_RUSTC_ARGS"
for arg do
    output=$arg
done
printf '#!/bin/sh\nexit "${MOCK_WASI_CORE_FAIL:-0}"\n' > "$output"
chmod +x "$output"
RUSTC
chmod +x "$work/bin/rustc"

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
test "$(list 0)" = "$(printf '%s\n' adr0030 gamma)"
test "$(list 1)" = "$(printf '%s\n' alpha zeta)"
test "$(list wasi)" = "$(printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041)"
sh "$script" run 0
test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --test adr0030 --test gamma)"

printf '%s\n' aardvark >> "$TEST_TARGETS"
test "$(list 0)" = "$(printf '%s\n' aardvark alpha zeta)"
test "$(list 1)" = "$(printf '%s\n' adr0030 gamma)"

MOCK_TEST_FAIL=9 run_fails 0
MOCK_METADATA_FAIL=1 run_fails 0
run_fails bogus

printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 > "$TEST_TARGETS"
: > "$TEST_ARGS"
sh "$script" run 0
sh "$script" run 1
test ! -s "$TEST_ARGS"

printf '%s\n' adr0037 >> "$TEST_TARGETS"
run_fails 0
grep -F 'duplicate target: adr0037' "$work/errors" > /dev/null
printf '%s\n' adr0037 adr0038 adr0039 adr0040 > "$TEST_TARGETS"
run_fails wasi
grep -F 'missing required target: adr0041' "$work/errors" > /dev/null

adr0059_i1_wasi_target_partition() {
  printf '%s\n' adr0030 adr0037 adr0038 adr0039 adr0040 adr0041 > "$TEST_TARGETS"
  test "$(list wasi-core)" = adr0037
  test "$(list wasi-regressions)" = "$(printf '%s\n' adr0038 adr0039 adr0040 adr0041)"
  test "$(list wasi)" = "$(printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041)"

  : > "$TEST_ARGS"
  sh "$script" run wasi-core
  test ! -s "$TEST_ARGS"
  grep -Fx 'tests/adr0037.rs' "$TEST_RUSTC_ARGS" > /dev/null
  grep -Fx -- '--test' "$TEST_RUSTC_ARGS" > /dev/null
  MOCK_WASI_CORE_FAIL=9 run_fails wasi-core

  sh "$script" run wasi-regressions
  test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --test adr0038 --test adr0039 --test adr0040 --test adr0041)"

  printf '%s\n' adr0037 >> "$TEST_TARGETS"
  run_fails wasi-core
  grep -F 'duplicate target: adr0037' "$work/errors" > /dev/null
  printf '%s\n' adr0030 adr0037 adr0038 adr0039 adr0040 > "$TEST_TARGETS"
  run_fails wasi-regressions
  grep -F 'missing required target: adr0041' "$work/errors" > /dev/null
}

adr0059_i1_wasi_target_partition

printf 'native test partition checks passed\n'
