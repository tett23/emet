//! A nested pattern reads each field from its own place on every backend: the evaluator, the
//! mSSA VM, native, and wasm.

mod backends;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use backends::assert_rows;

fn program(params: &str, value: &str) -> String {
    format!(
        "data W = M Int | P W W\n\n\
         k :: W -> Int\nk {params} = a * 100 + b * 10 + c\nk _ = 0\n\n\
         pub main :: Int\nmain = k ({value})\n"
    )
}

/// In native code, the first row gave `323`, and all the others but `right` were wrong too: a
/// later constructor took the stack slot of a leaf that a constructor on the heap still held.
#[test]
fn nested_patterns_read_their_own_fields() {
    let quads = "data W = M Int | P W W\n\n\
         k :: W -> Int\n\
         k (P (P (P (M a) (M b)) (M c)) (M d)) = a * 1000 + b * 100 + c * 10 + d\n\
         k (P (M a) (P (P (M b) (M c)) (M d))) = a * 1000 + b * 100 + c * 10 + d + 1\n\
         k (P (P (M a) (M b)) (P (M c) (M d))) = a * 1000 + b * 100 + c * 10 + d + 2\n\
         k _ = 0\n\npub main :: Int\nmain = k ";
    assert_rows(&[
        (
            "left",
            program("(P (P (M a) (M b)) (M c))", "P (P (M 1) (M 2)) (M 3)"),
            123,
        ),
        (
            "right",
            program("(P (M a) (P (M b) (M c)))", "P (M 1) (P (M 2) (M 3))"),
            123,
        ),
        (
            "left, three deep",
            format!("{quads}(P (P (P (M 1) (M 2)) (M 3)) (M 4))\n"),
            1234,
        ),
        (
            "left inside right",
            format!("{quads}(P (M 1) (P (P (M 2) (M 3)) (M 4)))\n"),
            1235,
        ),
        (
            "both sides",
            format!("{quads}(P (P (M 1) (M 2)) (P (M 3) (M 4)))\n"),
            1236,
        ),
    ]);
}
