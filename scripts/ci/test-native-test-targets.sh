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
  for shard in 0 1 wasi stdlib-native stdlib-wasm; do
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
case "${1-}" in
  '' | adr0065_*) ;;
  *)
    printf 'usage: %s [all-targets.jsonl unit-targets.jsonl | adr0065_CHECK]\n' "$0" >&2
    exit 2
    ;;
esac

mkdir "$work/bin"
export TEST_TARGETS="$work/targets"
export TEST_ARGS="$work/args"
export TEST_RUSTC_ARGS="$work/rustc-args"
export EMET_TEST_WEIGHTS="$work/weights"
: > "$EMET_TEST_WEIGHTS"
unset EMET_TEST_PROFILE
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
  'test --locked --test '* | 'test --locked --profile dev --test '* | 'test --locked --no-fail-fast '*)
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

weights() {
  printf '%s\n' "$@" | tr ' ' '\t' > "$EMET_TEST_WEIGHTS"
}

assignment() {
  printf '0:%s\n1:%s\n' "$(list 0 | tr '\n' ' ')" "$(list 1 | tr '\n' ' ')"
}

adr0065_i1_i2_i3_run_time_partition() {
  : > "$EMET_TEST_WEIGHTS"
  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 > "$TEST_TARGETS"
  test -z "$(list 0)"
  test -z "$(list 1)"

  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 beta alpha > "$TEST_TARGETS"
  weights 'alpha 5' 'beta 5'
  test "$(list 0)" = alpha
  test "$(list 1)" = beta

  # heavy goes to job 0; light and unknown (median of 7, 7 and 40 is 7) to job 1,
  # where the ties of weight 7 are ordered by name.
  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 light heavy unknown mid > "$TEST_TARGETS"
  weights '# comment' '' 'heavy 40' 'mid 7' 'light 7' 'gone 1000'
  test "$(list 0)" = "$(printf '%s\n' heavy)"
  test "$(list 1)" = "$(printf '%s\n' light mid unknown)"
  forward=$(assignment)
  printf '%s\n' unknown mid light heavy adr0041 adr0040 adr0039 adr0038 adr0037 > "$TEST_TARGETS"
  test "$(assignment)" = "$forward"

  # With an even count the median is the lower middle weight: 10 of 1, 10, 25, 30.
  weights 'a 10' 'b 30' 'c 25' 'd 1'
  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 u d c b a > "$TEST_TARGETS"
  test "$(list 0)" = "$(printf '%s\n' b u)"
  test "$(list 1)" = "$(printf '%s\n' a c d)"

  weights 'big 9' 'a 4' 'b 3' 'c 2'
  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 c b a big > "$TEST_TARGETS"
  test "$(list 0)" = big
  test "$(list 1)" = "$(printf '%s\n' a b c)"
  printf '%s\n' big a b c adr0041 adr0040 adr0039 adr0038 adr0037 > "$TEST_TARGETS"
  test "$(list 0)" = big

  : > "$EMET_TEST_WEIGHTS"
  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 > "$TEST_TARGETS"
  for name in e d c b a 9 8 7 6 5 4 3 2 1 0; do
    printf 'n%s\n' "$name" >> "$TEST_TARGETS"
  done
  test "$(list 0)" = "$(printf 'n%s\n' 0 2 4 6 8 a c e)"
  test "$(list 1)" = "$(printf 'n%s\n' 1 3 5 7 9 b d)"
  weights 'other 50'
  test "$(list 0)" = "$(printf 'n%s\n' 0 2 4 6 8 a c e)"
}

adr0065_i4_dedicated_targets() {
  weights 'adr0037 900' 'adr0038 800' 'adr0039 700' 'adr0040 600' 'adr0041 500' 'zeta 2' 'alpha 1'
  printf '%s\n' zeta adr0041 adr0040 alpha adr0039 adr0038 adr0037 > "$TEST_TARGETS"
  test "$(list 0)" = zeta
  test "$(list 1)" = alpha
  test "$(list wasi-core)" = adr0037
  test "$(list wasi-regressions)" = "$(printf '%s\n' adr0038 adr0039 adr0040 adr0041)"
}

adr0065_i5_invalid_weight_table() {
  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 alpha > "$TEST_TARGETS"
  for table in 'alpha 1|alpha 2' 'alpha 0' 'alpha -3' 'alpha 1.5' 'alpha x' 'alpha 01' \
    'alpha' 'alpha 1 2' ' 4'; do
    printf '%s\n' "$table" | tr '|' '\n' | tr ' ' '\t' > "$EMET_TEST_WEIGHTS"
    for shard in 0 1 wasi-core wasi-regressions; do
      : > "$TEST_ARGS"
      if sh "$script" list "$shard" > "$work/output" 2> "$work/errors"; then
        printf 'expected the weight table `%s` to fail\n' "$table" >&2
        exit 1
      fi
      test ! -s "$work/output"
      run_fails "$shard"
      test ! -s "$work/output"
      test ! -s "$TEST_ARGS"
    done
  done
  printf 'alpha\t1\nalpha\t2\n' > "$EMET_TEST_WEIGHTS"
  run_fails 0
  grep -F 'duplicate target: alpha' "$work/errors" > /dev/null
  EMET_TEST_WEIGHTS="$work/no-such-table" run_fails 0
  test ! -s "$work/output"
  : > "$EMET_TEST_WEIGHTS"
}

adr0065_i6_test_profile_by_event() {
  : > "$EMET_TEST_WEIGHTS"
  printf '%s\n' adr0030 adr0037 adr0038 adr0039 adr0040 adr0041 > "$TEST_TARGETS"
  : > "$TEST_ARGS"
  sh "$script" run wasi-regressions
  test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --test adr0038 --test adr0039 --test adr0040 --test adr0041)"
  : > "$TEST_ARGS"
  EMET_TEST_PROFILE= sh "$script" run wasi-regressions
  test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --test adr0038 --test adr0039 --test adr0040 --test adr0041)"
  : > "$TEST_ARGS"
  EMET_TEST_PROFILE=dev sh "$script" run wasi-regressions
  test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --profile dev --test adr0038 --test adr0039 --test adr0040 --test adr0041)"
  : > "$TEST_ARGS"
  EMET_TEST_PROFILE=release run_fails wasi-regressions
  grep -F 'unsupported EMET_TEST_PROFILE: release' "$work/errors" > /dev/null
  test ! -s "$TEST_ARGS"
}

adr0157_stdlib_shards() {
  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 adr0157 adr0157_wasm alpha > "$TEST_TARGETS"
  test "$(list 0)" = alpha
  test -z "$(list 1)"
  test "$(list wasi)" = "$(printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041)"
  test "$(list stdlib-native)" = adr0157
  test "$(list stdlib-wasm)" = adr0157_wasm
  : > "$TEST_ARGS"
  EMET_TEST_PROFILE=dev sh "$script" run stdlib-wasm
  test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --profile dev --test adr0157_wasm)"

  printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041 adr0157 > "$TEST_TARGETS"
  run_fails stdlib-wasm
  grep -F 'no target for the shard: stdlib-wasm' "$work/errors" > /dev/null
}

# Only DIR/support/wasmtime.rs looks for wasmtime, so that no test passes without
# running its Wasm part (Emet ADR 0162).
one_wasmtime_lookup() {
  others=$(cd "$1" && find . -name '*.rs' ! -path ./support/wasmtime.rs -exec grep -lF '"wasmtime"' {} + || true)
  if [ -n "$others" ]; then
    printf 'use tests/support/wasmtime.rs to find wasmtime, in:\n%s\n' "$others" >&2
    return 1
  fi
}

adr0162_i3_one_wasmtime_lookup() {
  mkdir -p "$work/tests/support" "$work/tests/nested"
  printf 'PathBuf::from("wasmtime")\n' > "$work/tests/support/wasmtime.rs"
  printf '// wasmtime\n' > "$work/tests/alpha.rs"
  one_wasmtime_lookup "$work/tests"
  cp "$work/tests/support/wasmtime.rs" "$work/tests/nested/beta.rs"
  if one_wasmtime_lookup "$work/tests" 2> "$work/errors"; then
    printf 'expected another lookup of wasmtime to fail\n' >&2
    exit 1
  fi
  grep -F './nested/beta.rs' "$work/errors" > /dev/null
  one_wasmtime_lookup "$(dirname "$script")/../../tests"
}

run_check() {
  case "$1" in
    adr0065_i1_i2_i3_run_time_partition | adr0065_i4_dedicated_targets | \
      adr0065_i5_invalid_weight_table | adr0065_i6_test_profile_by_event) "$1" ;;
    *)
      printf 'unknown check: %s\n' "$1" >&2
      exit 2
      ;;
  esac
}

if [ "$#" -eq 1 ]; then
  run_check "$1"
  exit 0
fi

adr0162_i3_one_wasmtime_lookup

printf '%s\n' adr0040 zeta adr0037 alpha adr0041 adr0039 adr0030 gamma adr0038 > "$TEST_TARGETS"
test "$(list 0)" = "$(printf '%s\n' adr0030 gamma)"
test "$(list 1)" = "$(printf '%s\n' alpha zeta)"
test "$(list wasi)" = "$(printf '%s\n' adr0037 adr0038 adr0039 adr0040 adr0041)"
sh "$script" run 0
test "$(cat "$TEST_ARGS")" = "$(printf '%s\n' test --locked --no-fail-fast --test adr0030 --test gamma)"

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
adr0065_i1_i2_i3_run_time_partition
adr0065_i4_dedicated_targets
adr0065_i5_invalid_weight_table
adr0065_i6_test_profile_by_event
adr0157_stdlib_shards

printf 'native test partition checks passed\n'
