use std::sync::Arc;

use super::cost::{StepLimit, Unmetered, WorkMeter};
use super::nat::{check_bits, check_power_bits, min_bits_of_digits};
use super::*;

const MASK: u64 = u64::MAX;

fn nat(n: u64) -> BigNat {
    BigNat::from_u64(n)
}

/// `2^exp`.
fn power_of_two(exp: u64) -> BigNat {
    nat(1).shl(exp).expect("a power")
}

fn int(raw: &str) -> BigInt {
    BigInt::from_decimal(raw, &mut Unmetered).expect(raw)
}

/// Counts the steps.
struct Steps(u64);

impl WorkMeter for Steps {
    fn charge(&mut self, steps: u64) -> Result<(), NumericError> {
        self.0 += steps;
        Ok(())
    }
}

/// The word `i` of the operand with `n` words. It is `r`, a word of the generator SplitMix64,
/// for the kind `0`.
fn word(kind: u8, n: u64, seed: u64, i: u64) -> u64 {
    let z = seed.wrapping_add((i + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let r = z ^ (z >> 31);
    match kind {
        0 => r,
        1 => [0, 0, MASK, MASK, 1, 1 << 63, MASK - 1, r >> 3][(r & 7) as usize],
        2 => MASK,
        // A power of two, and the next number.
        _ => u64::from(i == n - 1 || (kind == 4 && i == 0)),
    }
}

fn hex(text: &str) -> u64 {
    u64::from_str_radix(text, 16).expect("hexadecimal digits")
}

/// Reads `kind(1) words(4) seed(8) sign(1)`.
fn operand(text: &str) -> BigInt {
    let (kind, n, seed) = (hex(&text[..1]), hex(&text[1..5]), hex(&text[5..13]));
    let words = (0..n).map(|i| word(kind as u8, n, seed, i)).collect();
    BigInt::normalized(&text[13..] == "1", BigNat::from_words(words))
}

fn fold(hash: u64, word: u64) -> u64 {
    let hash = (hash ^ word).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    hash ^ (hash >> 32)
}

fn fold_int(hash: u64, n: &BigInt) -> u64 {
    let (is_negative, words) = n.to_sign_and_u64_words();
    words
        .into_iter()
        .fold(fold(hash, u64::from(is_negative)), fold)
}

/// Each line of the file has two operands and the hash of the results that the integers of
/// Python give, in hexadecimal digits: the sum, the difference, the product, the quotient,
/// the remainder, the greatest common divisor, the order, and the decimal digits of the first
/// operand. The kind `f` of the second operand is a power with the exponent `words`.
#[test]
fn adr0158_i1_arithmetic_matches_reference() {
    let lines = include_str!("../../tests/fixtures/adr0158/arithmetic.txt").lines();
    assert!(lines.clone().count() >= 2000);
    let m = &mut Unmetered;
    for line in lines {
        let x = operand(&line[..14]);
        let hash = if &line[14..15] == "f" {
            let exp = BigInt::from_nat(nat(hex(&line[15..19])));
            fold_int(0, &x.checked_pow(&exp, m).expect(line))
        } else {
            let y = operand(&line[14..28]);
            let (quot, rem) = if y.is_zero() {
                (BigInt::zero(), x.clone())
            } else {
                x.div_rem_trunc(&y, m).expect(line)
            };
            let text = x.to_decimal(m).expect(line);
            assert_eq!(BigInt::from_decimal(&text, m).as_ref(), Ok(&x), "{line}");
            let results = [
                x.checked_add(&y, m).expect(line),
                x.checked_sub(&y, m).expect(line),
                x.checked_mul(&y, m).expect(line),
                quot,
                rem,
                BigInt::from_nat(x.magnitude().gcd(y.magnitude(), m).expect(line)),
                BigInt::from_i64(x.cmp(&y) as i64),
            ];
            let hash = results.iter().fold(0, fold_int);
            text.bytes().fold(hash, |h, byte| fold(h, byte.into()))
        };
        assert_eq!(hash, hex(&line[28..]), "{line}");
    }
}

#[test]
fn adr0158_i1_algorithm_thresholds() {
    let m = &mut Unmetered;
    // `(2^a - 1) * (2^b - 1) = 2^(a + b) - 2^a - 2^b + 1`.
    let ones = |words: u64| {
        let power = BigInt::from_nat(power_of_two(words * 64));
        power.checked_sub(&BigInt::one(), &mut Unmetered).unwrap()
    };
    let lengths = [1, 2, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 257, 1100];
    for a in lengths {
        let digits = ones(a).to_decimal(m).unwrap();
        assert_eq!(int(&digits), ones(a), "{a}");
        for b in lengths {
            let product = ones(a).checked_mul(&ones(b), m).unwrap();
            let [sum, pa, pb] = [a + b, a, b].map(|n| BigInt::from_nat(power_of_two(n * 64)));
            let expected = sum.checked_sub(&pa, m).unwrap();
            let expected = expected.checked_sub(&pb, m).unwrap();
            let expected = expected.checked_add(&BigInt::one(), m).unwrap();
            assert_eq!(product, expected, "{a} {b}");
            let rest = ones(b).checked_sub(&BigInt::one(), m).unwrap();
            let dividend = product.checked_add(&rest, m).unwrap();
            assert_eq!(
                dividend.div_rem_trunc(&ones(b), m),
                Ok((ones(a), rest)),
                "{a} {b}"
            );
        }
    }
    // Digits with many zeros, around the powers of ten that split them.
    for exp in [
        18, 19, 20, 37, 38, 39, 607, 608, 609, 1216, 5000, 9728, 100_000,
    ] {
        let text = format!("1{}", "0".repeat(exp));
        assert_eq!(int(&text).to_string(), text);
        let below = int(&text).checked_sub(&BigInt::one(), m).unwrap();
        assert_eq!(below.to_string(), "9".repeat(exp));
        assert_eq!(int(&"9".repeat(exp)), below);
        assert_eq!(int(&format!("-000{text}")).to_string(), format!("-{text}"));
    }
}

#[test]
fn adr0158_i2_oversized_results_stop_before_allocation() {
    let limit = MAX_NUMERIC_BITS;
    let too_large = Err(NumericError::MagnitudeLimitExceeded);
    assert_eq!(check_bits(limit), Ok(()));
    assert_eq!(check_bits(limit + 1), too_large);
    // `2^n` has `n + 1` bits, and `3^n` at least as many.
    assert_eq!(check_power_bits(2, limit - 1), Ok(()));
    assert_eq!(check_power_bits(2, limit), too_large);
    assert_eq!(check_power_bits(64, u64::MAX), too_large);
    assert_eq!(check_power_bits(1, u64::MAX), Ok(()));

    // A step would be counted before an allocation.
    let m = &mut StepLimit::new(0);
    let two = BigInt::from_i64(2);
    for exp in [40, 70] {
        let exp = BigInt::from_nat(power_of_two(exp));
        let expected = Err(NumericError::MagnitudeLimitExceeded);
        assert_eq!(two.checked_pow(&exp, m), expected);
        assert_eq!(BigInt::one().checked_pow(&exp, m), Ok(BigInt::one()));
        assert_eq!(BigInt::zero().checked_pow(&exp, m), Ok(BigInt::zero()));
        let minus_one = BigInt::from_i64(-1);
        assert_eq!(minus_one.checked_pow(&exp, m), Ok(BigInt::one()));
    }
    let digits = u64::from(u32::MAX) * 30_102 / 100_000;
    assert_eq!(check_bits(min_bits_of_digits(digits)), Ok(()));
    assert!(check_bits(min_bits_of_digits(digits + 100_000)).is_err());
    let value = |raw| BigRat::from_decimal(raw, RatLimit::Value, &mut StepLimit::new(0));
    assert_eq!(
        value("1e1292913987"),
        Err(NumericError::MagnitudeLimitExceeded)
    );
    assert_eq!(
        value("1e-99999999999999999999"),
        Err(NumericError::MagnitudeLimitExceeded)
    );
    assert_eq!(
        value("1e99999999999999999999"),
        Err(NumericError::MagnitudeLimitExceeded)
    );
}

#[test]
fn adr0158_i4_small_values_add_no_steps() {
    let largest = BigInt::from_nat(power_of_two(4096))
        .checked_sub(&BigInt::one(), &mut Unmetered)
        .unwrap();
    let root = BigInt::from_nat(power_of_two(2048))
        .checked_sub(&BigInt::one(), &mut Unmetered)
        .unwrap();
    let m = &mut StepLimit::new(0);
    assert!(root.checked_mul(&root, m).is_ok());
    assert!(root.checked_pow(&BigInt::from_i64(2), m).is_ok());
    let powers = [(2, 4095), (3, 2584), (10, 1233)];
    for (base, exp) in powers {
        let power = BigInt::from_i64(base).checked_pow(&BigInt::from_i64(exp), m);
        assert!(power.is_ok(), "{base} {exp}");
    }
    assert!(largest.div_rem_trunc(&root, m).is_ok());
    assert!(largest.magnitude().gcd(root.magnitude(), m).is_ok());
    assert!(largest.checked_cmp(&largest, m).is_ok());
    let text = largest.to_decimal(m).unwrap();
    assert_eq!(text.len(), 1234);
    assert!(BigInt::from_decimal(&text, m).is_ok());
    let ratio = BigRat::new(root, power_of_two(4095), m).unwrap();
    assert!(ratio.checked_cmp(&BigRat::one(), m).is_ok());
    assert!(ratio.checked_add(&BigRat::one(), m).is_ok());

    // One more word counts.
    let one = BigInt::one();
    let sum = largest.checked_add(&one, m);
    assert_eq!(sum, Err(NumericError::WorkLimitExceeded));
    let product = largest.checked_mul(&BigInt::from_i64(2), m);
    assert_eq!(product, Err(NumericError::WorkLimitExceeded));
}

#[test]
fn adr0158_i5_steps_follow_the_estimates() {
    let words = |n: u64| BigInt::from_nat(power_of_two(n * 64 - 1));
    let steps = |work: &dyn Fn(&mut Steps)| {
        let mut meter = Steps(0);
        work(&mut meter);
        meter.0
    };
    let equal = steps(&|m| assert!(words(65537).checked_cmp(&words(65537), m).unwrap().is_eq()));
    assert_eq!(equal, 1024);
    let shorter = steps(&|m| assert!(words(100).checked_cmp(&words(101), m).unwrap().is_lt()));
    assert_eq!(shorter, 0);
    // A product of 128 words: 27648 products of words, and 256 words.
    let product = steps(&|m| drop(words(128).checked_mul(&words(128), m).unwrap()));
    assert_eq!(product, (9216 + 256 * 64) / 4096);
    let quotient = steps(&|m| drop(words(128).div_rem_trunc(&words(64), m).unwrap()));
    assert_eq!(quotient, (2 * 3072 + 129 * 64) / 4096);

    // The last squaring of a power is counted before the first.
    struct First(Vec<u64>);
    impl WorkMeter for First {
        fn charge(&mut self, steps: u64) -> Result<(), NumericError> {
            self.0.push(steps);
            Err(NumericError::WorkLimitExceeded)
        }
    }
    let mut first = First(Vec::new());
    let power = nat(2).checked_pow(&nat(4_000_000_000), &mut first);
    assert_eq!(power, Err(NumericError::WorkLimitExceeded));
    assert!(first.0 > vec![100_000_000], "{:?}", first.0);
}

#[test]
fn adr0158_i6_literal_limits() {
    let digits = |literal: &str| match parse_numeric_literal(literal) {
        Err(NumericError::LiteralTooLarge { digits }) => Some(digits),
        Err(error) => panic!("{error}"),
        Ok(_) => None,
    };
    let limit = power_of_two(4_194_304);
    let largest = limit.difference(&nat(1), &mut Unmetered).unwrap().1;
    let [largest, limit] = [largest, limit].map(|n| n.to_string());
    assert_eq!(digits(&largest), None);
    assert_eq!(digits(&limit), Some(1_262_612));
    assert_eq!(digits(&format!("0{largest}")), None);
    assert_eq!(digits(&"9".repeat(1_300_000)), Some(1_300_000));
    assert_eq!(digits(&format!("{largest}.0")), None);
    // The parts are smaller after the division by the factor `5`.
    assert_eq!(digits(&format!("0.{largest}")), None);
    let nines = "9".repeat(1_262_613);
    assert_eq!(digits(&format!("0.{nines}")), Some(1_262_613));
    let rows = [
        ("1e1262611", None),
        ("1e1262612", Some(1_262_613)),
        ("1e1000000000", Some(1_000_000_001)),
        ("1e-1262611", None),
        ("1e-1262612", Some(1_262_612)),
        ("1e-1000000000", Some(1_000_000_000)),
        ("0e1000000000", None),
        ("0.000e-99999999999999999999", None),
    ];
    for (literal, expected) in rows {
        assert_eq!(digits(literal), expected, "{literal}");
    }
    assert!(digits("1e99999999999999999999").is_some());
    let error = parse_numeric_literal("1e1262612").unwrap_err();
    assert_eq!(
        error.to_string(),
        "numeric literal is too large: 1262613 digits (limit is below 2^4194304)"
    );
}

#[test]
fn adr0158_i1_rational_numbers() {
    let m = &mut Unmetered;
    let rat = |raw: &str| BigRat::from_literal(raw).expect(raw);
    for (literal, expected) in [
        ("1.50", "3/2"),
        ("0.04", "1/25"),
        ("12.5e1", "125"),
        ("2.5e+3", "2500"),
        ("1024e-10", "1/9765625"),
        ("9765625e-10", "1/1024"),
        ("48828125e-10", "5/1024"),
        ("0.0", "0"),
        ("00.250e0", "1/4"),
    ] {
        assert_eq!(rat(literal).to_string(), expected, "{literal}");
    }
    for literal in [
        "", ".5", "1.", "1e", "1e+", "1E3", "1.5E3", "1e3E", "e3", "1.2.3", "1e2e3", "-1.5",
        "1e--2", "1. 5",
    ] {
        let error = Err(NumericError::InvalidLiteral(literal.to_owned()));
        assert_eq!(BigRat::from_literal(literal), error, "{literal}");
    }
    for text in [
        "1.5",
        "0.25",
        "2.0",
        "0.0009765625",
        "0.00001024",
        "123.456",
    ] {
        assert_eq!(rat(text).to_decimal_string(), text);
        assert_eq!(rat(text).negate().to_decimal_string(), format!("-{text}"));
    }
    let third = BigRat::new(BigInt::from_i64(-2), nat(6), m).unwrap();
    assert_eq!(third.to_decimal_string(), "-1/3");

    let power = |base, exp| nat(base).checked_pow(&nat(exp), &mut Unmetered).unwrap();
    let ratio = |a: BigNat, b: BigNat| BigRat::new(BigInt::from_nat(a), b, &mut Unmetered).unwrap();
    let (a, b) = (ratio(nat(1), power(3, 2000)), ratio(nat(1), power(5, 1500)));
    let sum = a.checked_add(&b, m).unwrap();
    assert_eq!(sum.checked_sub(&b, m).as_ref(), Ok(&a));
    assert_eq!(a.checked_cmp(&b, m), Ok(Ordering::Greater));
    assert_eq!(a.negate().checked_cmp(&b.negate(), m), Ok(Ordering::Less));
    let half = ratio(nat(1), nat(2));
    let small = ratio(nat(1), power(2, 4095)).checked_mul(&half, m).unwrap();
    assert_eq!(small, ratio(nat(1), power(2, 4096)));
    let quotient = ratio(power(6, 3000), power(5, 2000));
    let other = ratio(power(10, 1500), power(9, 1000));
    let product = quotient.checked_mul(&other, m).unwrap();
    assert_eq!(product.checked_div(&other, m).as_ref(), Ok(&quotient));
    assert_eq!(
        half.checked_pow(&BigInt::from_i64(-5000), m),
        Ok(BigRat::from_nat(power(2, 5000)))
    );
    assert_eq!(
        BigRat::zero().checked_pow(&BigInt::from_i64(-1), m),
        Err(NumericError::DivisionByZero)
    );
    assert_eq!(
        half.checked_div(&BigRat::zero(), m),
        Err(NumericError::DivisionByZero)
    );
}

#[test]
fn adr0158_i9_clone_shares_words() {
    let n = BigInt::from_nat(power_of_two(1_000_000));
    let words = |n: &BigInt| n.magnitude().words().as_ptr();
    assert_eq!(words(&n), words(&n.clone()));
    assert_eq!(words(&n), words(&n.negate()));
    assert_eq!(words(&n), words(&BigInt::from_nat(n.abs())));
    fn assert_shared<T: Send + Sync>(_: &Arc<T>) {}
    assert_shared(&Arc::new(n));
}
