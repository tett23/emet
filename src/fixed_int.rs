//! The range of the fixed-width integers and their arithmetic (Emet ADR 0144).
//!
//! The evaluator, the mSSA VM, and the compile-time check share these functions, so a
//! result that leaves the range of its type is found in the same way in all of them.

use std::fmt;

use crate::numeric::{BigInt, BigNat, NumericError, Unmetered, WorkMeter};
use crate::syntax::BinOp;

/// A fixed-width integer type. `Word` has the range of `Word64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FixedTy {
    /// 8, 16, 32, or 64.
    pub bits: u8,
    pub signed: bool,
}

/// Why an operation on fixed-width integers has no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixedError {
    /// The mathematical result is outside the range of the type.
    Overflow(FixedTy),
    /// An argument of a `Bits` function does not fit in 64 bits, or its result loses digits.
    Bits,
    /// The amount of a shift or a rotation, or the index of a bit, is negative.
    NegativeShift,
    Number(NumericError),
}

impl fmt::Display for FixedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Overflow(ty) => write!(f, "{OVERFLOW}: result does not fit in {ty}"),
            Self::Bits => write!(f, "{OVERFLOW}: result does not fit in 64 bits"),
            Self::NegativeShift => write!(f, "{OVERFLOW}: negative shift or bit index"),
            Self::Number(err) => write!(f, "{err}"),
        }
    }
}

impl From<NumericError> for FixedError {
    fn from(err: NumericError) -> Self {
        Self::Number(err)
    }
}

/// The start of the messages of `E04109`.
const OVERFLOW: &str = "fixed-width integer overflow";

impl fmt::Display for FixedTy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}{}",
            if self.signed { "Int" } else { "Word" },
            self.bits
        )
    }
}

impl FixedTy {
    /// The type constructors that [`Self::from_name`] knows.
    pub const NAMES: [&str; 9] = [
        "Int8", "Int16", "Int32", "Int64", "Word", "Word8", "Word16", "Word32", "Word64",
    ];

    pub const INT64: Self = Self {
        bits: 64,
        signed: true,
    };

    /// The type that the type constructor `name` names.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        let (signed, digits) = match name {
            "Word" => (false, "64"),
            _ => match name.strip_prefix("Int") {
                Some(digits) => (true, digits),
                None => (false, name.strip_prefix("Word")?),
            },
        };
        let bits = match digits {
            "8" => 8,
            "16" => 16,
            "32" => 32,
            "64" => 64,
            _ => return None,
        };
        Some(Self { bits, signed })
    }

    #[must_use]
    pub fn min(self) -> BigInt {
        if self.signed {
            BigInt::from_i64(i64::MIN >> (64 - u32::from(self.bits)))
        } else {
            BigInt::zero()
        }
    }

    #[must_use]
    pub fn max(self) -> BigInt {
        if self.signed {
            BigInt::from_i64(i64::MAX >> (64 - u32::from(self.bits)))
        } else {
            BigInt::from_nat(BigNat::from_u64(u64::MAX >> (64 - u32::from(self.bits))))
        }
    }

    #[must_use]
    pub fn contains(self, value: &BigInt) -> bool {
        *value >= self.min() && *value <= self.max()
    }

    /// `value`, or `None` when it is outside the range.
    #[must_use]
    pub fn check(self, value: &BigInt) -> Option<BigInt> {
        self.contains(value).then(|| value.clone())
    }

    /// `value`, or the overflow of this type.
    ///
    /// # Errors
    ///
    /// Returns [`FixedError::Overflow`] when `value` is outside the range.
    pub fn in_range(self, value: BigInt) -> Result<BigInt, FixedError> {
        if self.contains(&value) {
            Ok(value)
        } else {
            Err(FixedError::Overflow(self))
        }
    }

    /// The value of this type with the low `bits` digits of `value`.
    #[must_use]
    pub fn wrap(self, value: &BigInt) -> BigInt {
        let unused = 64 - u32::from(self.bits);
        let low = value.magnitude().low_word();
        let low = if value.is_neg() {
            low.wrapping_neg()
        } else {
            low
        } << unused;
        if self.signed {
            BigInt::from_i64((low as i64) >> unused)
        } else {
            BigInt::from_nat(BigNat::from_u64(low >> unused))
        }
    }

    /// The result of the arithmetic operator `op` on integers, checked against the range.
    ///
    /// # Errors
    ///
    /// Returns [`FixedError`] when the result is outside the range, and when the operation
    /// has no result.
    pub fn arithmetic(self, op: BinOp, a: &BigInt, b: &BigInt) -> Result<BigInt, FixedError> {
        // The numbers have at most 64 bits, or the result is an error without a calculation.
        let meter = &mut Unmetered;
        let value = match op {
            BinOp::Add => a.checked_add(b, meter)?,
            BinOp::Sub => a.checked_sub(b, meter)?,
            BinOp::Mul => a.checked_mul(b, meter)?,
            BinOp::Mod => a.div_rem_trunc(b, meter)?.1,
            BinOp::Pow => {
                // The power of any other base with a larger exponent leaves every range.
                let small_base = a.abs() <= BigNat::one();
                if !small_base && !b.is_neg() && *b > BigInt::from_i64(64) {
                    return Err(FixedError::Overflow(self));
                }
                a.checked_pow(b, meter)?
            }
            _ => {
                return Err(FixedError::Number(NumericError::InvalidLiteral(format!(
                    "`{op}` has no fixed-width result"
                ))));
            }
        };
        self.in_range(value)
    }
}

/// `value` as a signed 64-bit integer.
#[must_use]
pub fn to_i64(value: &BigInt) -> Option<i64> {
    let magnitude = value.magnitude().to_u64()?;
    if value.is_neg() {
        0i64.checked_sub_unsigned(magnitude)
    } else {
        i64::try_from(magnitude).ok()
    }
}

/// The quotient and the remainder with `0 <= remainder < |b|`.
///
/// # Errors
///
/// Returns [`NumericError::DivisionByZero`] when `b` is `0`.
pub fn div_mod(
    a: &BigInt,
    b: &BigInt,
    meter: &mut impl WorkMeter,
) -> Result<(BigInt, BigInt), NumericError> {
    let (quot, rem) = a.div_rem_trunc(b, meter)?;
    if !rem.is_neg() {
        return Ok((quot, rem));
    }
    let step = BigInt::from_i64(if b.is_neg() { 1 } else { -1 });
    Ok((
        quot.checked_add(&step, meter)?,
        rem.checked_add(&BigInt::from_nat(b.abs()), meter)?,
    ))
}

/// What a function of `std::Int` or `std::Word` does with a fixed width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixedOp {
    Min,
    Max,
    /// The conversion to or from the type.
    Convert,
    /// The conversion that keeps only the last bits.
    WrapTo,
    /// `add`, `sub`, or `mul`.
    Checked(BinOp),
    /// `wrappingAdd`, `wrappingSub`, or `wrappingMul`.
    Wrapping(BinOp),
}

impl FixedOp {
    #[must_use]
    pub const fn arity(self) -> usize {
        match self {
            Self::Min | Self::Max => 0,
            Self::Convert | Self::WrapTo => 1,
            Self::Checked(_) | Self::Wrapping(_) => 2,
        }
    }
}

/// The type and the operation of the function `name` of `std::Int` or `std::Word`.
/// `None` for a function without a fixed width.
#[must_use]
pub fn function(name: &str) -> Option<(FixedTy, FixedOp)> {
    let (type_name, function) = match name.strip_prefix("Int.") {
        Some(function) => ("Int", function),
        None => ("Word", name.strip_prefix("Word.")?),
    };
    let digits = function.find(|c: char| c.is_ascii_digit())?;
    let (function, digits) = function.split_at(digits);
    let ty = FixedTy::from_name(&format!("{type_name}{digits}"))?;
    let op = match function.strip_suffix(type_name).unwrap_or(function) {
        "minBound" => FixedOp::Min,
        "maxBound" => FixedOp::Max,
        "to" | "from" => FixedOp::Convert,
        "wrapTo" => FixedOp::WrapTo,
        "add" => FixedOp::Checked(BinOp::Add),
        "sub" => FixedOp::Checked(BinOp::Sub),
        "mul" => FixedOp::Checked(BinOp::Mul),
        "wrappingAdd" => FixedOp::Wrapping(BinOp::Add),
        "wrappingSub" => FixedOp::Wrapping(BinOp::Sub),
        "wrappingMul" => FixedOp::Wrapping(BinOp::Mul),
        _ => return None,
    };
    Some((ty, op))
}

/// Applies the function `name` of `std::Int` or `std::Word` that has a fixed width.
/// `None` when `name` is another function, or when the number of arguments is wrong.
#[must_use]
pub fn call(name: &str, args: &[BigInt]) -> Option<Result<BigInt, FixedError>> {
    let (ty, op) = function(name)?;
    Some(match (op, args) {
        (FixedOp::Min, []) => Ok(ty.min()),
        (FixedOp::Max, []) => Ok(ty.max()),
        (FixedOp::Convert, [value]) => ty.in_range(value.clone()),
        (FixedOp::WrapTo, [value]) => Ok(ty.wrap(value)),
        (FixedOp::Checked(op), [a, b]) => ty
            .in_range(a.clone())
            .and_then(|_| ty.in_range(b.clone()))
            .and_then(|_| ty.arithmetic(op, a, b)),
        (FixedOp::Wrapping(op), [a, b]) => {
            let (a, b) = (&ty.wrap(a), &ty.wrap(b));
            let value = match op {
                BinOp::Add => a.checked_add(b, &mut Unmetered),
                BinOp::Sub => a.checked_sub(b, &mut Unmetered),
                _ => a.checked_mul(b, &mut Unmetered),
            };
            value.map(|n| ty.wrap(&n)).map_err(FixedError::Number)
        }
        _ => return None,
    })
}

/// Whether the function `name` of `std::Int` or `std::Word` has a `Nat` as its result.
#[must_use]
pub fn returns_nat(name: &str) -> bool {
    (name.starts_with("Word.") && !name.contains("64"))
        || matches!(name, "Word.toWord64" | "Word.fromWord64")
}

/// The result of a function of `std::Bits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BitsValue {
    Int(i64),
    Bool(bool),
}

/// Applies the function `name` of `std::Bits`, which reads an `Int` as a signed 64-bit
/// integer. `None` when `name` is another function, or when the number of arguments is
/// wrong.
#[must_use]
pub fn call_bits(name: &str, args: &[BigInt]) -> Option<Result<BitsValue, FixedError>> {
    let function = name.strip_prefix("Bits.")?;
    let value = |n: &BigInt| to_i64(n).ok_or(FixedError::Bits);
    let result = match (function, args) {
        ("bitSize", [_]) => Ok(BitsValue::Int(64)),
        ("bitNot", [a]) => value(a).map(|a| BitsValue::Int(!a)),
        ("popCount", [a]) => value(a).map(|a| BitsValue::Int(i64::from(a.count_ones()))),
        ("bitAnd" | "bitOr" | "bitXor", [a, b]) => value(a).and_then(|a| {
            let b = value(b)?;
            Ok(BitsValue::Int(match function {
                "bitAnd" => a & b,
                "bitOr" => a | b,
                _ => a ^ b,
            }))
        }),
        (_, [a, amount]) => {
            let shift = shift_function(function)?;
            value(a).and_then(|a| {
                if amount.is_neg() {
                    return Err(FixedError::NegativeShift);
                }
                shift(a, amount)
            })
        }
        _ => return None,
    };
    Some(result)
}

type ShiftFunction = fn(i64, &BigInt) -> Result<BitsValue, FixedError>;

/// The function `name` of a 64-bit value and an amount that is not negative.
fn shift_function(name: &str) -> Option<ShiftFunction> {
    /// The amount when it is less than 64.
    fn small(amount: &BigInt) -> Option<u32> {
        to_i64(amount)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n < 64)
    }
    /// The amount modulo 64.
    fn turn(amount: &BigInt) -> u32 {
        (amount.magnitude().low_word() % 64) as u32
    }
    fn int(value: i64) -> Result<BitsValue, FixedError> {
        Ok(BitsValue::Int(value))
    }
    Some(match name {
        "shiftL" => |a, amount| match small(amount) {
            Some(s) if (a << s) >> s == a => int(a << s),
            _ if a == 0 => int(0),
            _ => Err(FixedError::Bits),
        },
        "wrappingShiftL" => |a, amount| int(small(amount).map_or(0, |s| a << s)),
        "shiftR" => |a, amount| int(a >> small(amount).unwrap_or(63)),
        "unsignedShiftR" => {
            |a, amount| int(small(amount).map_or(0, |s| (a.cast_unsigned() >> s).cast_signed()))
        }
        "rotateL" => |a, amount| int(a.rotate_left(turn(amount))),
        "rotateR" => |a, amount| int(a.rotate_right(turn(amount))),
        "setBit" => |a, index| int(small(index).map_or(a, |s| a | (1 << s))),
        "clearBit" => |a, index| int(small(index).map_or(a, |s| a & !(1 << s))),
        "complementBit" => |a, index| int(small(index).map_or(a, |s| a ^ (1 << s))),
        "testBit" => |a, index| {
            Ok(BitsValue::Bool(
                small(index).is_some_and(|s| (a >> s) & 1 == 1),
            ))
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYPES: [&str; 9] = [
        "Int8", "Int16", "Int32", "Int64", "Word8", "Word16", "Word32", "Word64", "Word",
    ];

    fn ty(name: &str) -> FixedTy {
        FixedTy::from_name(name).expect(name)
    }

    #[test]
    fn ranges_of_the_types() {
        assert_eq!(ty("Int8").min().to_string(), "-128");
        assert_eq!(ty("Int8").max().to_string(), "127");
        assert_eq!(ty("Word8").min().to_string(), "0");
        assert_eq!(ty("Word32").max().to_string(), "4294967295");
        assert_eq!(ty("Int64").min().to_string(), "-9223372036854775808");
        assert_eq!(ty("Int64").max().to_string(), "9223372036854775807");
        assert_eq!(ty("Word").max().to_string(), "18446744073709551615");
        for name in ["Int", "Nat", "Word128", "Words", "Integer"] {
            assert_eq!(FixedTy::from_name(name), None, "{name}");
        }
    }

    #[test]
    fn check_and_wrap_agree_inside_the_range() {
        let one = BigInt::from_i64(1);
        for name in TYPES {
            let ty = ty(name);
            for value in [ty.min(), BigInt::zero(), one.clone(), ty.max()] {
                assert_eq!(ty.check(&value), Some(value.clone()), "{name}");
                assert_eq!(ty.wrap(&value), value, "{name}");
            }
            let above = ty.max().checked_add(&one, &mut Unmetered).unwrap();
            let below = ty.min().checked_sub(&one, &mut Unmetered).unwrap();
            assert_eq!(ty.check(&above), None, "{name}");
            assert_eq!(ty.check(&below), None, "{name}");
            assert_eq!(ty.wrap(&above), ty.min(), "{name}");
            assert_eq!(ty.wrap(&below), ty.max(), "{name}");
        }
    }

    #[test]
    fn eight_bit_wrapping_matches_rust() {
        for n in -1000i64..1000 {
            let value = BigInt::from_i64(n);
            let signed = i64::from(n as i8);
            let unsigned = i64::from(n as u8);
            assert_eq!(ty("Int8").wrap(&value), BigInt::from_i64(signed), "{n}");
            assert_eq!(ty("Word8").wrap(&value), BigInt::from_i64(unsigned), "{n}");
        }
    }

    #[test]
    fn sixty_four_bit_values_convert() {
        for n in [i64::MIN, i64::MIN + 1, -1, 0, 1, i64::MAX] {
            assert_eq!(to_i64(&BigInt::from_i64(n)), Some(n));
        }
        assert_eq!(to_i64(&int("9223372036854775808")), None);
        assert_eq!(to_i64(&int("-9223372036854775809")), None);
    }

    #[test]
    fn powers_do_not_compute_values_outside_the_range() {
        let pow = |b: i64, e: i64| {
            ty("Int8").arithmetic(BinOp::Pow, &BigInt::from_i64(b), &BigInt::from_i64(e))
        };
        assert_eq!(pow(2, 6), Ok(BigInt::from_i64(64)));
        assert_eq!(pow(-2, 7), Ok(BigInt::from_i64(-128)));
        assert_eq!(pow(-1, 1000), Ok(BigInt::from_i64(1)));
        assert_eq!(pow(-1, i64::MAX), Ok(BigInt::from_i64(-1)));
        assert_eq!(pow(2, 7), Err(FixedError::Overflow(ty("Int8"))));
        assert_eq!(pow(2, i64::MAX), Err(FixedError::Overflow(ty("Int8"))));
        assert_eq!(
            pow(2, -1),
            Err(FixedError::Number(NumericError::NegativeExponent))
        );
    }

    #[test]
    fn div_mod_has_a_remainder_from_zero() {
        for a in -20i64..=20 {
            for b in (-7i64..=7).filter(|b| *b != 0) {
                let (q, r) = div_mod(&BigInt::from_i64(a), &BigInt::from_i64(b), &mut Unmetered)
                    .expect("b != 0");
                assert_eq!(q, BigInt::from_i64(a.div_euclid(b)), "{a} {b}");
                assert_eq!(r, BigInt::from_i64(a.rem_euclid(b)), "{a} {b}");
            }
        }
    }

    fn int(raw: &str) -> BigInt {
        BigInt::from_decimal(raw, &mut Unmetered).expect(raw)
    }

    fn apply(name: &str, args: &[&str]) -> Result<String, String> {
        let args: Vec<BigInt> = args.iter().map(|a| int(a)).collect();
        if let Some(result) = call(name, &args) {
            return result.map(|v| v.to_string()).map_err(|e| e.to_string());
        }
        match call_bits(name, &args).expect(name) {
            Ok(BitsValue::Int(n)) => Ok(n.to_string()),
            Ok(BitsValue::Bool(b)) => Ok(b.to_string()),
            Err(err) => Err(err.to_string()),
        }
    }

    #[test]
    fn functions_of_the_fixed_widths() {
        let ok = |v: &str| Ok(v.to_owned());
        let no = |ty: &str| {
            Err(format!(
                "fixed-width integer overflow: result does not fit in {ty}"
            ))
        };
        assert_eq!(apply("Int.minBound16", &[]), ok("-32768"));
        assert_eq!(apply("Word.maxBound64", &[]), ok("18446744073709551615"));
        assert_eq!(apply("Int.toInt8", &["-128"]), ok("-128"));
        assert_eq!(apply("Int.toInt8", &["128"]), no("Int8"));
        assert_eq!(apply("Word.toWord8", &["-1"]), no("Word8"));
        assert_eq!(apply("Int.add8", &["127", "1"]), no("Int8"));
        assert_eq!(apply("Word.add8", &["300", "-200"]), no("Word8"));
        assert_eq!(apply("Word.sub64", &["0", "1"]), no("Word64"));
        assert_eq!(apply("Int.wrappingAdd8", &["127", "1"]), ok("-128"));
        assert_eq!(apply("Word.wrappingSub8", &["0", "1"]), ok("255"));
        assert_eq!(
            apply("Int.wrappingMul64", &["9223372036854775807", "2"]),
            ok("-2")
        );
        assert_eq!(apply("Int.wrapToInt8", &["18446744073709551617"]), ok("1"));
        assert_eq!(apply("Word.wrapToWord8", &["-1"]), ok("255"));
        assert_eq!(call("Int.abs", &[int("1")]), None);
        assert_eq!(call("Word.fromNat", &[int("1")]), None);
        assert_eq!(call("Int.toInt128", &[int("1")]), None);
    }

    #[test]
    fn bits_do_not_lose_digits() {
        let ok = |v: &str| Ok(v.to_owned());
        let lost = Err("fixed-width integer overflow: result does not fit in 64 bits".to_owned());
        let negative = Err("fixed-width integer overflow: negative shift or bit index".to_owned());
        let min = "-9223372036854775808";
        for (name, a, b, want) in [
            ("shiftL", "1", "62", ok("4611686018427387904")),
            ("shiftL", "1", "63", lost.clone()),
            ("shiftL", "-1", "63", ok(min)),
            ("shiftL", "0", "64", ok("0")),
            ("shiftL", "1", "64", lost.clone()),
            ("shiftL", "1", "-1", negative.clone()),
            ("shiftR", "8", "64", ok("0")),
            ("shiftR", "-8", "18446744073709551616", ok("-1")),
            ("shiftR", "8", "-1", negative.clone()),
            ("bitXor", "9223372036854775808", "1", lost),
            ("setBit", "0", "63", ok(min)),
            ("clearBit", "-1", "63", ok("9223372036854775807")),
            ("testBit", "-1", "64", ok("false")),
            ("unsignedShiftR", "-1", "60", ok("15")),
            ("unsignedShiftR", "-1", "0", ok("-1")),
            ("unsignedShiftR", "-1", "64", ok("0")),
            ("unsignedShiftR", "1", "-1", negative.clone()),
            ("wrappingShiftL", "1", "63", ok(min)),
            ("wrappingShiftL", "1", "64", ok("0")),
            ("rotateL", "1", "64", ok("1")),
            ("rotateR", "1", "1", ok(min)),
            ("rotateL", "1", "-1", negative),
        ] {
            assert_eq!(
                apply(&format!("Bits.{name}"), &[a, b]),
                want,
                "{name} {a} {b}"
            );
        }
    }
}
