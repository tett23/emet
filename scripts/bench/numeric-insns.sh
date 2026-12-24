#!/bin/sh
# Count the instructions of a calculation of src/numeric.rs (Emet ADR 0158, A5).
#
# The module is compiled on its own with optimization. macOS counts with
# proc_pid_rusage, and other systems with cachegrind of valgrind. RUSTC names the
# compiler (default rustc).
# mul, div, show and gcd print the instructions of one calculation: a product of
# numbers of 2000 bits, and the others on numbers of 4000 bits, with a divisor of
# 2000 bits. A name with -growth prints the ratio of 2048 words to 1024 words.
# Usage: sh scripts/bench/numeric-insns.sh mul|div|show|gcd|mul-growth|div-growth|show-growth
set -eu

case ${1-} in
    mul | div | show | gcd | mul-growth | div-growth | show-growth) name=$1 ;;
    *)
        printf 'usage: %s mul|div|show|gcd|mul-growth|div-growth|show-growth\n' "$0" >&2
        exit 2
        ;;
esac

root=$(CDPATH= cd -- "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/emet-numeric-insns.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
ln -s "$root/src/numeric.rs" "$root/src/numeric" "$tmp/"

{
    printf '#![allow(dead_code)]\nmod numeric;\n'
    cat << 'RUST'
use numeric::{BigInt, Unmetered};
use std::hint::black_box;

#[cfg(target_os = "macos")]
fn instructions() -> u64 {
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    // rusage_info_v4: a UUID of two words, and then ri_instructions as the 30th field.
    let mut info = [0_u64; 64];
    let pid = std::process::id() as i32;
    // SAFETY: The buffer is larger than rusage_info_v4.
    assert_eq!(unsafe { proc_pid_rusage(pid, 4, info.as_mut_ptr()) }, 0);
    info[31]
}

#[cfg(not(target_os = "macos"))]
fn instructions() -> u64 {
    0
}

/// A power of `base` with `bits` bits or a few more.
fn number(base: i64, bits: u64) -> BigInt {
    let exponent = (bits as f64 / (base as f64).log2()).ceil() as i64;
    BigInt::from_i64(base)
        .checked_pow(&BigInt::from_i64(exponent), &mut Unmetered)
        .expect("a number")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bits: u64 = args[2].parse().expect("bits");
    let count: u64 = args[3].parse().expect("count");
    let (x, y, half) = (number(3, bits), number(5, bits), number(7, bits / 2));
    let run: Box<dyn Fn()> = match args[1].as_str() {
        "mul" => Box::new(move || drop(black_box(x.checked_mul(&y, &mut Unmetered)))),
        "div" => Box::new(move || drop(black_box(x.div_rem_trunc(&half, &mut Unmetered)))),
        "show" => Box::new(move || drop(black_box(x.to_decimal(&mut Unmetered)))),
        _ => Box::new(move || drop(black_box(x.gcd(&y, &mut Unmetered)))),
    };
    let start = instructions();
    for _ in 0..count {
        run();
    }
    println!("{}", (instructions() - start) / count.max(1));
}
RUST
} > "$tmp/main.rs"
"${RUSTC:-rustc}" --edition 2024 -C opt-level=3 -o "$tmp/bench" "$tmp/main.rs" 2> "$tmp/rustc.log" || {
    cat "$tmp/rustc.log" >&2
    exit 1
}

# The instructions of the program with $3 calculations.
total() {
    valgrind --tool=cachegrind --cache-sim=no --cachegrind-out-file=/dev/null \
        "$tmp/bench" "$1" "$2" "$3" 2>&1 > /dev/null |
        awk '/I *refs:/ { gsub(",", "", $NF); print $NF }'
}

# The instructions of one calculation $1 on numbers of $2 bits.
measure() {
    if [ "$(uname -s)" = Darwin ]; then
        "$tmp/bench" "$1" "$2" 200
    else
        before=$(total "$1" "$2" 0)
        after=$(total "$1" "$2" 20)
        printf '%s\n' "$(((after - before) / 20))"
    fi
}

case $name in
    mul) measure mul 2000 ;;
    div | show | gcd) measure "$name" 4000 ;;
    *)
        op=${name%-growth}
        small=$(measure "$op" 65536)
        large=$(measure "$op" 131072)
        awk -v small="$small" -v large="$large" 'BEGIN { printf "%.2f\n", large / small }'
        ;;
esac
