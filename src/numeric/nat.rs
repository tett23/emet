//! Natural numbers of any size (Emet ADR 0158).

use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

use super::cost::{self, FREE_WORDS, Unmetered, WorkMeter};
use super::{MAX_NUMERIC_BITS, NumericError, words};

/// Arbitrary-precision non-negative integer. A copy of a value shares its words.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BigNat(Repr);

/// Each value has one form: a value that fits in one word is always `Small`.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Repr {
    Small(u64),
    /// Little-endian words. The last one is not `0`.
    Large(Arc<Vec<u64>>),
}

/// Shows words of 32 bits, the form that the records of the corpus keep (ADR 0068).
impl fmt::Debug for BigNat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let words = self.words().iter();
        let mut limbs: Vec<u32> = words.flat_map(|w| [*w as u32, (w >> 32) as u32]).collect();
        if limbs.last() == Some(&0) {
            limbs.pop();
        }
        f.debug_struct("BigNat").field("limbs", &limbs).finish()
    }
}

impl BigNat {
    /// Returns `0`.
    #[must_use]
    pub const fn zero() -> Self {
        Self::from_u64(0)
    }

    /// Returns `1`.
    #[must_use]
    pub const fn one() -> Self {
        Self::from_u64(1)
    }

    /// Constructs a `BigNat` from a `u64`.
    #[must_use]
    pub const fn from_u64(n: u64) -> Self {
        Self(Repr::Small(n))
    }

    pub(super) fn from_words(mut words: Vec<u64>) -> Self {
        words::trim(&mut words);
        match words[..] {
            [] => Self::zero(),
            [word] => Self::from_u64(word),
            _ => Self(Repr::Large(Arc::new(words))),
        }
    }

    pub(super) fn words(&self) -> &[u64] {
        match &self.0 {
            Repr::Small(0) => &[],
            Repr::Small(word) => std::slice::from_ref(word),
            Repr::Large(words) => words,
        }
    }

    /// Parses an unsigned decimal digit string (`[0-9]+`).
    pub fn from_decimal(raw: &str, meter: &mut impl WorkMeter) -> Result<Self, NumericError> {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(NumericError::invalid_literal(raw));
        }
        Self::from_digits(raw.trim_start_matches('0'), meter)
    }

    /// The value of `digits`, which are decimal digits without a leading `0`.
    pub(super) fn from_digits(
        digits: &str,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let bits = min_bits_of_digits(digits.len() as u64);
        check_bits(bits)?;
        let len = bits.div_ceil(64);
        if len > FREE_WORDS {
            meter.charge(cost::steps(cost::decimal(len), len))?;
        }
        let out = Self::from_words(words::from_decimal(digits.as_bytes())?);
        out.check_limit()?;
        Ok(out)
    }

    /// The decimal digits.
    pub fn to_decimal(&self, meter: &mut impl WorkMeter) -> Result<String, NumericError> {
        let len = cost::len(self);
        if len > FREE_WORDS {
            meter.charge(cost::steps(cost::decimal(len), len))?;
        }
        words::to_decimal(self.words())
    }

    /// Returns `true` if `self == 0`.
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        matches!(self.0, Repr::Small(0))
    }

    /// Returns `true` if `self == 1`.
    #[must_use]
    pub const fn is_one(&self) -> bool {
        matches!(self.0, Repr::Small(1))
    }

    /// Returns `true` if `self` is not a multiple of `2`.
    #[must_use]
    pub fn is_odd(&self) -> bool {
        self.words().first().is_some_and(|word| word & 1 == 1)
    }

    /// Returns the number of bits needed to represent `self` (`0` for zero).
    #[must_use]
    pub fn bit_len(&self) -> u64 {
        self.words().last().map_or(0, |top| {
            cost::len(self) * 64 - u64::from(top.leading_zeros())
        })
    }

    /// Converts to `u64` if `self <= u64::MAX`.
    #[must_use]
    pub const fn to_u64(&self) -> Option<u64> {
        match self.0 {
            Repr::Small(word) => Some(word),
            Repr::Large(_) => None,
        }
    }

    /// The low 64 bits.
    #[must_use]
    pub fn low_word(&self) -> u64 {
        self.words().first().copied().unwrap_or(0)
    }

    /// Exports little-endian base-`2^64` words with trailing zeros trimmed.
    #[must_use]
    pub fn to_u64_words(&self) -> Vec<u64> {
        self.words().to_vec()
    }

    /// Checks whether `self` has at most [`MAX_NUMERIC_BITS`] bits.
    pub fn check_limit(&self) -> Result<(), NumericError> {
        check_bits(self.bit_len())
    }

    /// The order of the two values.
    pub fn checked_cmp(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Ordering, NumericError> {
        self.charge_comparison(rhs, meter)?;
        Ok(self.cmp(rhs))
    }

    /// Counts the work of a comparison with `rhs`.
    pub(super) fn charge_comparison(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<(), NumericError> {
        let len = cost::len(self);
        if len > FREE_WORDS && len == cost::len(rhs) {
            meter.charge(cost::steps(0, len))?;
        }
        Ok(())
    }

    /// The sum.
    pub fn checked_add(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let sum = self.add_unbounded(rhs, meter)?;
        sum.check_limit()?;
        Ok(sum)
    }

    pub(super) fn add_unbounded(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &rhs.0)
            && let Some(sum) = a.checked_add(*b)
        {
            return Ok(Self::from_u64(sum));
        }
        let len = cost::len(self).max(cost::len(rhs));
        if len > FREE_WORDS {
            meter.charge(cost::steps(0, len))?;
        }
        let sum = Self::from_words(words::add(self.words(), rhs.words())?);
        if len == FREE_WORDS && cost::len(&sum) > len {
            meter.charge(cost::steps(0, len + 1))?;
        }
        Ok(sum)
    }

    /// `|self - rhs|`, and whether `self < rhs`.
    pub(super) fn difference(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<(bool, Self), NumericError> {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &rhs.0) {
            return Ok((a < b, Self::from_u64(a.abs_diff(*b))));
        }
        let len = cost::len(self).max(cost::len(rhs));
        if len > FREE_WORDS {
            meter.charge(cost::steps(0, len))?;
        }
        let is_less = self < rhs;
        let (large, small) = if is_less { (rhs, self) } else { (self, rhs) };
        let words = words::sub(large.words(), small.words())?;
        Ok((is_less, Self::from_words(words)))
    }

    /// The product.
    pub fn checked_mul(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if !self.is_zero() && !rhs.is_zero() {
            check_bits(self.bit_len() + rhs.bit_len() - 1)?;
        }
        let product = self.mul_unbounded(rhs, meter)?;
        product.check_limit()?;
        Ok(product)
    }

    /// The product, which can be larger than the limit. Only for the calculations before a
    /// `Rat` is reduced, and for comparisons.
    pub(super) fn mul_unbounded(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &rhs.0)
            && let Some(product) = a.checked_mul(*b)
        {
            return Ok(Self::from_u64(product));
        }
        let (a, b) = (cost::len(self), cost::len(rhs));
        let steps = |words| cost::steps(cost::product(a, b), words);
        let is_small = a.max(b) <= FREE_WORDS;
        if !is_small {
            meter.charge(steps(a + b))?;
        }
        let product = Self::from_words(words::mul(self.words(), rhs.words())?);
        // The factors do not tell whether the product is a word longer.
        if is_small && cost::len(&product) > FREE_WORDS {
            meter.charge(steps(a + b))?;
        }
        Ok(product)
    }

    /// The quotient and the remainder.
    pub fn div_rem(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<(Self, Self), NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if let (Repr::Small(a), Repr::Small(b)) = (&self.0, &rhs.0) {
            return Ok((Self::from_u64(a / b), Self::from_u64(a % b)));
        }
        if self < rhs {
            return Ok((Self::zero(), self.clone()));
        }
        let (a, b) = (cost::len(self), cost::len(rhs));
        if a > FREE_WORDS {
            meter.charge(cost::steps(cost::division(a, b), a + 1))?;
        }
        let (quot, rem) = words::div_rem(self.words(), rhs.words())?;
        Ok((Self::from_words(quot), Self::from_words(rem)))
    }

    /// The quotient of `rhs` that divides `self`.
    pub(super) fn div_exact(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if rhs.is_one() {
            return Ok(self.clone());
        }
        Ok(self.div_rem(rhs, meter)?.0)
    }

    /// Greatest common divisor.
    pub fn gcd(&self, other: &Self, meter: &mut impl WorkMeter) -> Result<Self, NumericError> {
        if self.is_one() || other.is_one() {
            return Ok(Self::one());
        }
        let (a, b) = (cost::len(self), cost::len(other));
        if a.max(b) > FREE_WORDS && a.min(b) > 0 {
            meter.charge(cost::steps(cost::gcd(a, b), a.min(b)))?;
        }
        let (mut a, mut b) = (self.clone(), other.clone());
        while !b.is_zero() {
            let (_, rem) = a.div_rem(&b, &mut Unmetered)?;
            (a, b) = (b, rem);
        }
        Ok(a)
    }

    /// The power.
    pub fn checked_pow(
        &self,
        exp: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if exp.is_zero() || self.is_one() {
            return Ok(Self::one());
        }
        if self.is_zero() {
            return Ok(Self::zero());
        }
        let bits = self.bit_len();
        let exp = exp.to_u64().ok_or(NumericError::MagnitudeLimitExceeded)?;
        check_power_bits(bits, exp)?;
        // The length of the largest factor, which the last squaring uses.
        let last = ((bits - 1) * (exp / 2) + 1).div_ceil(64);
        let mut paid = 0;
        if last > FREE_WORDS {
            paid = cost::steps(cost::product(last, last), 2 * last);
            meter.charge(paid)?;
        }
        let mut meter = PowerMeter { meter, paid };
        let mut power = self.clone();
        for at in (0..exp.ilog2()).rev() {
            power = power.checked_mul(&power, &mut meter)?;
            if exp >> at & 1 == 1 {
                power = power.checked_mul(self, &mut meter)?;
            }
        }
        Ok(power)
    }

    /// The number of bits `0` below the lowest `1`, for a value that is not `0`.
    pub(super) fn trailing_zeros(&self) -> u64 {
        words::trailing_zeros(self.words())
    }

    /// `self * 2^bits`, without a check of the limit.
    pub(crate) fn shl(&self, bits: u64) -> Result<Self, NumericError> {
        Ok(Self::from_words(words::shl(self.words(), bits)?))
    }

    pub(super) fn shr(&self, bits: u64) -> Result<Self, NumericError> {
        Ok(Self::from_words(words::shr(self.words(), bits)?))
    }
}

/// Counts the products of a power, after the steps `paid`, which were counted for all of
/// them before the first.
struct PowerMeter<'m, M> {
    meter: &'m mut M,
    paid: u64,
}

impl<M: WorkMeter> WorkMeter for PowerMeter<'_, M> {
    fn charge(&mut self, steps: u64) -> Result<(), NumericError> {
        let covered = steps.min(self.paid);
        self.paid -= covered;
        self.meter.charge(steps - covered)
    }
}

/// Checks that a value with `bits` bits is within the limit.
pub(super) const fn check_bits(bits: u64) -> Result<(), NumericError> {
    if bits > MAX_NUMERIC_BITS {
        return Err(NumericError::MagnitudeLimitExceeded);
    }
    Ok(())
}

/// Stops when a power is certainly too large, for a base with `bits` bits that is not `0`.
pub(super) fn check_power_bits(bits: u64, exp: u64) -> Result<(), NumericError> {
    let min = u128::from(bits - 1) * u128::from(exp) + 1;
    check_bits(u64::try_from(min).unwrap_or(u64::MAX))
}

/// The fewest bits of a number with `digits` digits, the first of which is not `0`.
pub(super) fn min_bits_of_digits(digits: u64) -> u64 {
    /// `log2 10`, rounded down.
    const BITS_PER_DIGIT_E10: u128 = 33_219_280_948;
    if digits == 0 {
        return 0;
    }
    let bits = u128::from(digits - 1) * BITS_PER_DIGIT_E10 / 10_000_000_000 + 1;
    u64::try_from(bits).unwrap_or(u64::MAX)
}

impl Ord for BigNat {
    fn cmp(&self, other: &Self) -> Ordering {
        words::cmp(self.words(), other.words())
    }
}

impl PartialOrd for BigNat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BigNat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_decimal(&mut Unmetered).map_err(|_| fmt::Error)?)
    }
}
