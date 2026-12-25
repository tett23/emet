//! Tests of `__decode` and `__encode`, which no module of a program can name (Emet ADR 0146).

use super::{FloatArg, FloatResult, Floating, function};
use crate::numeric::{BigInt, NumericValue, Unmetered};

fn apply(name: &str, args: &[FloatArg<'_>]) -> FloatResult {
    let (width, op) = function(name).expect("a function");
    let result = op.apply(width, args, &mut Unmetered);
    result.expect("a number").expect("arguments of the types")
}

fn encode(ty: &str, m: BigInt, e: i64) -> Floating {
    let args = [m, BigInt::from_i64(e)].map(|n| FloatArg::Exact(NumericValue::Int(n)));
    match apply(&format!("{ty}.__encode"), &args) {
        FloatResult::Floating(x) => x,
        _ => panic!("`__encode` returns a number"),
    }
}

fn decode(x: Floating) -> (BigInt, i64) {
    let name = format!("{}.__decode", x.width());
    match apply(&name, &[FloatArg::Floating(x)]) {
        FloatResult::Decoded(m, e) => (m, e),
        _ => panic!("`__decode` returns two integers"),
    }
}

fn int(n: i64) -> BigInt {
    BigInt::from_i64(n)
}

#[test]
fn adr0146_i3_encode_rounds_once() {
    let cases = [
        (0, 5000, 0.0),
        (-1, -1080, -0.0),
        (1, -1080, 0.0),
        (1, -1074, 5.0e-324),
        // Halfway between zero and the smallest number, and above it.
        (1, -1075, 0.0),
        (3, -1076, 5.0e-324),
        ((1 << 53) + 1, 0, 9_007_199_254_740_992.0),
        ((1 << 53) + 3, 0, 9_007_199_254_740_996.0),
        (1, 1023, 8.988_465_674_311_58e307),
        (1, 1024, f64::INFINITY),
        (-1, i64::MAX, f64::NEG_INFINITY),
        (-7, i64::MIN, -0.0),
    ];
    for (m, e, expected) in cases {
        assert_eq!(encode("Double", int(m), e), expected.into(), "{m} {e}");
    }
    // A step over binary64 would round `1 + 2^-24 + 2^-60` twice.
    let m = (1 << 60) + (1 << 36) + 1;
    assert_eq!(encode("Float", int(m), -60), 1.000_000_1_f32.into());
    assert_eq!(encode("Float", int(-1), 128), f32::NEG_INFINITY.into());
}

#[test]
fn adr0146_i3_decode_gives_the_significand() {
    let cases = [
        (0.0, 0, 0),
        (-0.0, 0, 0),
        (1.0, 1 << 52, -52),
        (-1.5, -3 << 51, -52),
        (5.0e-324, 1 << 52, -1126),
        (f64::INFINITY, 1 << 52, 972),
        (f64::NEG_INFINITY, -1 << 52, 972),
        (f64::NAN, 3 << 51, 972),
    ];
    for (x, m, e) in cases {
        assert_eq!(decode(x.into()), (int(m), e), "{x}");
    }
    assert_eq!(decode(f32::NAN.into()), (int(3 << 22), 105));
    for x in [0.1, -2.5e-310, f64::MAX, 1e22] {
        let (m, e) = decode(x.into());
        assert_eq!(encode("Double", m, e), x.into(), "{x}");
    }
}
