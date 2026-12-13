#!/bin/sh
# Measure nested Cargo commands without changing their arguments or output.
set -eu
[ "$#" -gt 0 ] || exit 2
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
mkdir "$work/bin" "$work/records"
export EMET_CARGO_TRACE_DIR="$work/records"
EMET_REAL_CARGO=$(command -v cargo)
export EMET_REAL_CARGO
cat > "$work/bin/cargo" <<'WRAPPER'
#!/bin/sh
set -eu

case "${1-}: $* " in
  'build:'*' --target wasm32-wasip1 '*|'clippy:'*' --target wasm32-wasip1 '*) ;;
  *) exec "$EMET_REAL_CARGO" "$@" ;;
esac

profile=debug
case " $* " in *' --release '*) profile=release ;; esac
record=$(mktemp -d "$EMET_CARGO_TRACE_DIR/cargo.XXXXXX")
result=0
# Preserve Cargo's redirected stdout and stderr as seen by the integration tests,
# while capturing the POSIX time report separately.
{
  /usr/bin/time -p sh -c 'stderr=$1; shift; exec "$@" 2>"$stderr"' sh "$record/stderr" "$EMET_REAL_CARGO" "$@"
} 2>"$record/time" || result=$?
cat "$record/stderr" >&2
seconds=$(awk '$1 == "real" {print $2}' "$record/time")
compiled=$(awk '$1 == "Compiling" {print $2}' "$record/stderr" | paste -sd, -)
checked=$(awk '$1 == "Checking" {print $2}' "$record/stderr" | paste -sd, -)
jq -cn --arg command "$1" --arg profile "$profile" --arg flags "${RUSTFLAGS-}" \
  --arg args "$*" --arg compiled "$compiled" --arg checked "$checked" \
  --arg seconds "$seconds" --argjson status "$result" \
  '{command:$command,profile:$profile,rustflags:$flags,arguments:$args,
    elapsed_seconds:($seconds|tonumber),compiled:$compiled,checked:$checked,status:$status}' \
  > "$record/event" || true
exit "$result"
WRAPPER
chmod +x "$work/bin/cargo"
result=0
PATH="$work/bin:$PATH" "$@" || result=$?
for event in "$work"/records/cargo.*/event; do
  [ -f "$event" ] || continue
  sed 's/^/wasi-cargo: /' "$event"
done
exit "$result"
