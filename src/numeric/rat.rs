//! Rational numbers of any size (Emet ADR 0158).

use std::cmp::Ordering;
use std::fmt;

use super::cost::{self, FREE_WORDS, Unmetered, WorkMeter};
use super::{BigInt, BigNat, NumericError, check_literal_digits, check_literal_value};

/// Exact normalized rational number `num / den` (`den > 0`, `gcd(|num|, den) == 1`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BigRat {
    num: BigInt,
    den: BigNat,
}

/// The largest parts of a `Rat` that decimal text can give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RatLimit {
    /// The limit of a literal, [`super::MAX_EXACT_INT_WORDS`].
    Literal,
    /// The limit of a value, [`super::MAX_NUMERIC_BITS`].
    Value,
}

/// The digits of a number, rounded when it has no finite decimal form.
pub enum RoundedDecimal {
    /// The last `places` of the digits are after the decimal point.
    Digits { digits: String, places: u64 },
    /// The number of places when the form is finite.
    TooLong { places: Option<u64> },
}

/// Decimal text: `digits * 10^exp`. The digits have no `0` at an end.
struct Decimal {
    digits: String,
    exp: Exponent,
}

/// A power of ten, `10^n` or `1 / 10^n`.
enum Exponent {
    Up(u64),
    Down(u64),
}

/// The meter of a calculation whose operands have at most [`FREE_WORDS`] words.
enum RatMeter<'m, M> {
    Free,
    Counted(&'m mut M),
}

impl<M: WorkMeter> WorkMeter for RatMeter<'_, M> {
    fn charge(&mut self, steps: u64) -> Result<(), NumericError> {
        match self {
            Self::Free => Ok(()),
            Self::Counted(meter) => meter.charge(steps),
        }
    }
}

impl BigRat {
    /// Returns `0`.
    #[must_use]
    pub const fn zero() -> Self {
        Self::from_int(BigInt::zero())
    }

    /// Returns `1`.
    #[must_use]
    pub const fn one() -> Self {
        Self::from_int(BigInt::one())
    }

    /// Constructs a normalized `BigRat` from numerator and denominator.
    pub fn new(num: BigInt, den: BigNat, meter: &mut impl WorkMeter) -> Result<Self, NumericError> {
        if den.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if num.is_zero() {
            return Ok(Self::zero());
        }
        let gcd = num.mag.gcd(&den, meter)?;
        let mag = num.mag.div_exact(&gcd, meter)?;
        Self::reduced(num.neg, mag, den.div_exact(&gcd, meter)?)
    }

    /// The number with the parts `mag` and `den`, which have no common factor.
    fn reduced(neg: bool, mag: BigNat, den: BigNat) -> Result<Self, NumericError> {
        mag.check_limit()?;
        den.check_limit()?;
        Ok(Self {
            num: BigInt::normalized(neg, mag),
            den,
        })
    }

    fn is_small(&self) -> bool {
        cost::len(&self.num.mag).max(cost::len(&self.den)) <= FREE_WORDS
    }

    /// Calculates with `body`. Only a large result counts when the operands are small.
    fn metered<M: WorkMeter>(
        operands: &[&Self],
        meter: &mut M,
        body: impl FnOnce(&mut RatMeter<'_, M>) -> Result<Self, NumericError>,
    ) -> Result<Self, NumericError> {
        if !operands.iter().all(|x| x.is_small()) {
            return body(&mut RatMeter::Counted(meter));
        }
        let result = body(&mut RatMeter::Free)?;
        if !result.is_small() {
            let words = cost::len(&result.num.mag) + cost::len(&result.den);
            meter.charge(cost::steps(0, words))?;
        }
        Ok(result)
    }

    /// Returns the value as a `BigInt` when it is integral (denominator `1`).
    #[must_use]
    pub fn to_integer(&self) -> Option<BigInt> {
        self.den.is_one().then(|| self.num.clone())
    }

    /// The denominator without its factors `2` and `5`, and the number of each of them.
    fn decimal_factors(
        &self,
        meter: &mut impl WorkMeter,
    ) -> Result<(BigNat, u64, u64), NumericError> {
        let twos = self.den.trailing_zeros();
        let (rest, fives) = without_fives(self.den.shr(twos)?, u64::MAX, meter)?;
        Ok((rest, twos, fives))
    }

    /// The magnitude with at most `max_places` digits after the decimal point. A number
    /// without a finite form keeps 17 digits.
    pub fn rounded_decimal(
        &self,
        max_places: u64,
        meter: &mut impl WorkMeter,
    ) -> Result<RoundedDecimal, NumericError> {
        /// The digits after the first one.
        const ROUNDED_DIGITS: u64 = 16;
        let ten = BigNat::from_u64(10);
        let (mag, den) = (&self.num.mag, &self.den);
        let (rest, twos, fives) = self.decimal_factors(meter)?;
        let places = if rest.is_one() {
            let places = twos.max(fives);
            if places > max_places {
                return Ok(RoundedDecimal::TooLong {
                    places: Some(places),
                });
            }
            places
        } else if mag.checked_cmp(den, meter)?.is_ge() {
            // The number of digits before the decimal point, after the first one.
            let mut digits = 0;
            let mut scaled = den.mul_unbounded(&ten, meter)?;
            while digits < ROUNDED_DIGITS && scaled.checked_cmp(mag, meter)?.is_le() {
                scaled = scaled.mul_unbounded(&ten, meter)?;
                digits += 1;
            }
            ROUNDED_DIGITS - digits
        } else {
            let mut zeros = 1;
            let mut scaled = mag.mul_unbounded(&ten, meter)?;
            while scaled.checked_cmp(den, meter)?.is_lt() {
                scaled = scaled.mul_unbounded(&ten, meter)?;
                zeros += 1;
                if ROUNDED_DIGITS + zeros > max_places {
                    return Ok(RoundedDecimal::TooLong { places: None });
                }
            }
            ROUNDED_DIGITS + zeros
        };
        let power = ten.checked_pow(&BigNat::from_u64(places), meter)?;
        let scaled = mag.mul_unbounded(&power, meter)?;
        let (quot, rem) = scaled.div_rem(den, meter)?;
        let is_up = rem
            .add_unbounded(&rem, meter)?
            .checked_cmp(den, meter)?
            .is_ge();
        let rounded = if is_up {
            quot.add_unbounded(&BigNat::one(), meter)?
        } else {
            quot
        };
        Ok(RoundedDecimal::Digits {
            digits: rounded.to_decimal(meter)?,
            places,
        })
    }

    /// `num`, or `num/den` when the denominator is not `1`.
    pub fn to_fraction(&self, meter: &mut impl WorkMeter) -> Result<String, NumericError> {
        let mut text = self.num.to_decimal(meter)?;
        if !self.den.is_one() {
            text.push('/');
            text.push_str(&self.den.to_decimal(meter)?);
        }
        Ok(text)
    }

    /// Formats the value as an Emet `Rat` literal (`1.5`, `-0.25`, `2.0`).
    ///
    /// Falls back to `num/den` when the denominator has a prime factor other
    /// than 2 and 5, because no finite decimal literal exists then.
    #[must_use]
    pub fn to_decimal_string(&self) -> String {
        self.finite_decimal().unwrap_or_else(|| self.to_string())
    }

    fn finite_decimal(&self) -> Option<String> {
        let (rest, twos, fives) = self.decimal_factors(&mut Unmetered).ok()?;
        if !rest.is_one() {
            return None;
        }
        // `10^digits / den` has only the factors that `den` lacks.
        let digits = twos.max(fives).max(1);
        let scaled = power_of_five(digits - fives)
            .and_then(|power| self.num.mag.mul_unbounded(&power, &mut Unmetered))
            .and_then(|n| n.shl(digits - twos))
            .and_then(|n| n.to_decimal(&mut Unmetered))
            .ok()?;
        let digits = usize::try_from(digits).ok()?;
        let padded = format!("{scaled:0>width$}", width = digits + 1);
        let (int_part, frac_part) = padded.split_at(padded.len() - digits);
        let sign = if self.num.neg { "-" } else { "" };
        Some(format!("{sign}{int_part}.{frac_part}"))
    }

    /// Widens a `BigInt` to `BigRat`.
    #[must_use]
    pub const fn from_int(num: BigInt) -> Self {
        Self {
            num,
            den: BigNat::one(),
        }
    }

    /// Widens a `BigNat` to `BigRat`.
    #[must_use]
    pub const fn from_nat(num: BigNat) -> Self {
        Self::from_int(BigInt::from_nat(num))
    }

    /// Parses an exact `Rat` literal (`[0-9]+(\.[0-9]+)?(e[+-]?[0-9]+)?` with `.` or `e`).
    ///
    /// Rejects leading dots (`.5`), trailing dots (`1.`), and uppercase `E` (`1E3`).
    pub fn from_literal(raw: &str) -> Result<Self, NumericError> {
        Self::from_decimal(raw, RatLimit::Literal, &mut Unmetered)
    }

    /// The same as [`Self::from_literal`], with the limit `limit`. The digits and the exponent
    /// show most of the values above it before a value is made.
    pub fn from_decimal(
        raw: &str,
        limit: RatLimit,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let Decimal { digits, exp } = Decimal::parse(raw)?;
        if digits.is_empty() {
            return Ok(Self::zero());
        }
        let len = digits.len() as u64;
        let too_large = |digits| match limit {
            RatLimit::Literal => NumericError::LiteralTooLarge { digits },
            RatLimit::Value => NumericError::MagnitudeLimitExceeded,
        };
        match exp {
            Exponent::Up(exp) => {
                let total = len.saturating_add(exp);
                if limit == RatLimit::Literal {
                    check_literal_digits(total)?;
                }
                super::nat::check_bits(super::nat::min_bits_of_digits(total))?;
                let power = BigNat::from_u64(10).checked_pow(&BigNat::from_u64(exp), meter)?;
                let value = BigNat::from_digits(&digits, meter)?.checked_mul(&power, meter)?;
                if limit == RatLimit::Literal {
                    check_literal_value(&value, total)?;
                }
                Ok(Self::from_nat(value))
            }
            Exponent::Down(exp) => {
                // The digits do not end with `0`, so the denominator keeps all its factors
                // `2` or all its factors `5`.
                let max_bits = match limit {
                    RatLimit::Literal => super::MAX_EXACT_INT_WORDS as u64 * 64,
                    RatLimit::Value => super::MAX_NUMERIC_BITS,
                };
                if exp >= max_bits {
                    return Err(too_large(exp));
                }
                // At most `5^exp`, which has less than `7 * exp / 10` digits, divides them.
                if limit == RatLimit::Literal {
                    check_literal_digits(len.saturating_sub(exp * 7 / 10 + 1))
                        .map_err(|_| too_large(len))?;
                }
                let mag = BigNat::from_digits(&digits, meter)?;
                let twos = mag.trailing_zeros().min(exp);
                let (mag, fives) = without_fives(mag.shr(twos)?, exp, meter)?;
                let den = BigNat::from_u64(5)
                    .checked_pow(&BigNat::from_u64(exp - fives), meter)?
                    .shl(exp - twos)?;
                if limit == RatLimit::Literal {
                    check_literal_value(&mag, len)?;
                    check_literal_value(&den, exp)?;
                }
                Self::reduced(false, mag, den)
            }
        }
    }

    /// Returns the numerator.
    #[must_use]
    pub const fn numerator(&self) -> &BigInt {
        &self.num
    }

    /// Returns the positive denominator.
    #[must_use]
    pub const fn denominator(&self) -> &BigNat {
        &self.den
    }

    /// Returns `true` if `self == 0`.
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        self.num.is_zero()
    }

    /// Returns `-self`.
    #[must_use]
    pub fn negate(&self) -> Self {
        Self {
            num: self.num.negate(),
            den: self.den.clone(),
        }
    }

    /// The order of the two values, which can need two products.
    pub fn checked_cmp(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Ordering, NumericError> {
        if self.is_small() && rhs.is_small() {
            return self.compare(rhs, &mut Unmetered);
        }
        self.compare(rhs, meter)
    }

    fn compare(&self, rhs: &Self, meter: &mut impl WorkMeter) -> Result<Ordering, NumericError> {
        self.den.charge_comparison(&rhs.den, meter)?;
        if self.den == rhs.den || self.num.neg != rhs.num.neg {
            return self.num.checked_cmp(&rhs.num, meter);
        }
        let lhs_mag = self.num.mag.mul_unbounded(&rhs.den, meter)?;
        let rhs_mag = rhs.num.mag.mul_unbounded(&self.den, meter)?;
        let order = lhs_mag.checked_cmp(&rhs_mag, meter)?;
        Ok(if self.num.neg { order.reverse() } else { order })
    }

    /// Exact addition.
    pub fn checked_add(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        Self::metered(&[self, rhs], meter, |meter| {
            let scale = |x: &Self, by: &BigNat, meter: &mut _| {
                let mag = x.num.mag.mul_unbounded(by, meter)?;
                Ok::<_, NumericError>(BigInt::normalized(x.num.neg, mag))
            };
            let lhs = scale(self, &rhs.den, meter)?;
            let sum = lhs.add_unbounded(&scale(rhs, &self.den, meter)?, meter)?;
            let den = self.den.mul_unbounded(&rhs.den, meter)?;
            Self::new(sum, den, meter)
        })
    }

    /// Exact subtraction.
    pub fn checked_sub(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        self.checked_add(&rhs.negate(), meter)
    }

    /// Exact multiplication.
    pub fn checked_mul(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if self.is_zero() || rhs.is_zero() {
            return Ok(Self::zero());
        }
        Self::metered(&[self, rhs], meter, |meter| {
            // Dividing first makes the products the reduced parts.
            let (a, d) = coprime(&self.num.mag, &rhs.den, meter)?;
            let (c, b) = coprime(&rhs.num.mag, &self.den, meter)?;
            let mag = a.checked_mul(&c, meter)?;
            let den = b.checked_mul(&d, meter)?;
            Self::reduced(self.num.neg ^ rhs.num.neg, mag, den)
        })
    }

    /// `1 / self`, for a value that is not `0`.
    fn reciprocal(&self) -> Result<Self, NumericError> {
        if self.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        Ok(Self {
            num: BigInt::normalized(self.num.neg, self.den.clone()),
            den: self.num.abs(),
        })
    }

    /// Exact division.
    pub fn checked_div(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        self.checked_mul(&rhs.reciprocal()?, meter)
    }

    /// Exact integer exponentiation (supporting negative integer exponents).
    pub fn checked_pow(
        &self,
        exp: &BigInt,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if exp.is_neg() {
            return self.reciprocal()?.checked_pow(&exp.negate(), meter);
        }
        // The powers of numbers without a common factor have none.
        Ok(Self {
            num: self.num.checked_pow(exp, meter)?,
            den: self.den.checked_pow(&exp.mag, meter)?,
        })
    }
}

/// `a` and `b` without their common factors.
fn coprime(
    a: &BigNat,
    b: &BigNat,
    meter: &mut impl WorkMeter,
) -> Result<(BigNat, BigNat), NumericError> {
    let gcd = a.gcd(b, meter)?;
    Ok((a.div_exact(&gcd, meter)?, b.div_exact(&gcd, meter)?))
}

fn power_of_five(exp: u64) -> Result<BigNat, NumericError> {
    BigNat::from_u64(5).checked_pow(&BigNat::from_u64(exp), &mut Unmetered)
}

/// Divides `n`, which is not `0`, by `5` at most `max` times while no remainder is left.
/// Returns the number of divisions too.
fn without_fives(
    mut n: BigNat,
    max: u64,
    meter: &mut impl WorkMeter,
) -> Result<(BigNat, u64), NumericError> {
    // `5`, `5^2`, `5^4`, and so on.
    let mut powers = vec![BigNat::from_u64(5)];
    let mut count = 0;
    let mut divide = |power: &BigNat, exp: u64, meter: &mut _| -> Result<bool, NumericError> {
        if exp > max - count {
            return Ok(false);
        }
        let (quot, rem) = n.div_rem(power, meter)?;
        if rem.is_zero() {
            (n, count) = (quot, count + exp);
        }
        Ok(rem.is_zero())
    };
    while let Some(power) = powers.last()
        && divide(power, 1 << (powers.len() - 1), meter)?
    {
        powers.push(power.mul_unbounded(power, meter)?);
    }
    for (i, power) in powers.iter().enumerate().rev() {
        divide(power, 1 << i, meter)?;
    }
    Ok((n, count))
}

impl Decimal {
    fn parse(raw: &str) -> Result<Self, NumericError> {
        let error = || NumericError::invalid_literal(raw);
        let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let (mantissa, exp) = match raw.split_once('e') {
            Some((mantissa, exp)) => (mantissa, Some(exp)),
            None => (raw, None),
        };
        let (int_digits, frac_digits) = match mantissa.split_once('.') {
            Some((int, frac)) if is_digits(frac) => (int, frac),
            None => (mantissa, ""),
            Some(_) => return Err(error()),
        };
        let is_down = exp.is_some_and(|exp| exp.starts_with('-'));
        let exp = exp.map(|exp| exp.strip_prefix(['+', '-']).unwrap_or(exp));
        if !is_digits(int_digits) || !exp.is_none_or(is_digits) {
            return Err(error());
        }
        // Larger exponents are above every limit.
        let exp = exp.map_or(0, |exp| exp.parse::<i64>().unwrap_or(i64::MAX));

        let digits = [int_digits, frac_digits].concat();
        let kept = digits.trim_end_matches('0');
        let zeros = (digits.len() - kept.len()) as i64;
        let exp = if is_down { -exp } else { exp };
        let exp = exp
            .saturating_sub(frac_digits.len() as i64)
            .saturating_add(zeros);
        Ok(Self {
            digits: kept.trim_start_matches('0').to_owned(),
            exp: if exp < 0 {
                Exponent::Down(exp.unsigned_abs())
            } else {
                Exponent::Up(exp.unsigned_abs())
            },
        })
    }
}

impl Ord for BigRat {
    /// The order for uses in the compiler. A running program uses [`Self::checked_cmp`],
    /// because the products can be large.
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare(other, &mut Unmetered)
            .expect("the memory for a comparison of numbers")
    }
}

impl PartialOrd for BigRat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BigRat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_fraction(&mut Unmetered).map_err(|_| fmt::Error)?)
    }
}
