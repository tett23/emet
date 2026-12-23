//! Emet ADR 0157: the rows of `tests/adr0157.rs` on wasm32-wasip1. A missing `wasmtime`
//! fails the tests. `EMET_WASMTIME` can name another executable.

#[path = "adr0157/common.rs"]
#[allow(dead_code)]
mod common;

use common::{
    APPENDS, LENGTHS, SAME_NAME, Target, build_and_run, check_callback_order, check_expressions,
    check_large_rows, check_random_programs, check_rejected_rows, check_value_rows,
    constructor_rows, value_rows,
};

fn wasm(source: &str) -> Result<i64, String> {
    build_and_run(Target::Wasm, source, &[])
}

#[test]
fn adr0157_i2_a1_table_agrees_on_every_backend() {
    check_value_rows("wasm", &value_rows(), wasm);
}

#[test]
fn adr0157_i3_i4_unsupported_is_rejected() {
    check_rejected_rows(Target::Wasm);
}

#[test]
fn adr0157_i5_list_and_string_append() {
    check_expressions("wasm", APPENDS, wasm);
}

#[test]
fn adr0157_i6_lengths_count_characters() {
    check_expressions("wasm", LENGTHS, wasm);
}

#[test]
fn adr0157_i7_qualified_constructors() {
    check_expressions("wasm", &constructor_rows(), wasm);
    assert_eq!(wasm(SAME_NAME), Ok(1123));
}

#[test]
fn adr0157_i9_large_inputs() {
    check_large_rows("wasm", wasm);
}

#[test]
fn adr0157_i10_callback_order() {
    check_callback_order(Target::Wasm);
}

#[test]
fn adr0157_a2_random_inputs() {
    check_random_programs(wasm);
}
