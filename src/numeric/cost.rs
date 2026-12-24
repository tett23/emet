//! The work of the calculations on large numbers, in steps of the evaluator (Emet ADR 0158).

use super::{BigNat, NumericError};

/// The length of the shorter factor from which the estimate of a product halves it.
const HALVED_WORDS: u64 = 32;

/// Counts the work of calculations as steps. The evaluator and the mSSA VM implement it.
pub trait WorkMeter {
    /// Adds `steps`, or returns [`NumericError::WorkLimitExceeded`] when too few are left.
    fn charge(&mut self, steps: u64) -> Result<(), NumericError>;
}

/// Counts nothing, for calculations inside the compiler and for the output of results.
pub struct Unmetered;

impl WorkMeter for Unmetered {
    fn charge(&mut self, _steps: u64) -> Result<(), NumericError> {
        Ok(())
    }
}

/// A limit on the steps, for calculations outside of an evaluation.
pub struct StepLimit {
    limit: u64,
    spent: u64,
}

impl StepLimit {
    #[must_use]
    pub const fn new(limit: u64) -> Self {
        Self { limit, spent: 0 }
    }

    /// The steps so far. After [`NumericError::WorkLimitExceeded`] it is above the limit.
    #[must_use]
    pub const fn spent(&self) -> u64 {
        self.spent
    }
}

impl WorkMeter for StepLimit {
    fn charge(&mut self, steps: u64) -> Result<(), NumericError> {
        self.spent = self.spent.saturating_add(steps);
        if self.spent > self.limit {
            return Err(NumericError::WorkLimitExceeded);
        }
        Ok(())
    }
}

/// Up to this length, a number adds no steps.
pub(super) const FREE_WORDS: u64 = 64;
/// The products of words in one step.
const PRODUCTS_PER_STEP: u128 = 4096;
/// The words of a result, or the compared words, in one step.
const WORDS_PER_STEP: u128 = 64;

/// The length of `n` in words.
pub(super) fn len(n: &BigNat) -> u64 {
    n.words().len() as u64
}

/// The steps of a calculation with `products` products of words and a result of `words`.
pub(super) fn steps(products: u128, words: u64) -> u64 {
    let scale = PRODUCTS_PER_STEP / WORDS_PER_STEP;
    let total = products.saturating_add(u128::from(words) * scale) / PRODUCTS_PER_STEP;
    u64::try_from(total).unwrap_or(u64::MAX)
}

/// The products of words in a product of numbers with `a` and `b` words.
pub(super) fn product(a: u64, b: u64) -> u128 {
    let (long, short) = (a.max(b), a.min(b));
    if short < HALVED_WORDS {
        return u128::from(long) * u128::from(short);
    }
    let halvings = short.div_ceil(HALVED_WORDS).next_power_of_two().ilog2();
    u128::from(long.div_ceil(short)) * (1024 * 3_u128.pow(halvings))
}

/// The products of words in a division of numbers with `a` and `b` words.
pub(super) fn division(a: u64, b: u64) -> u128 {
    product((a + 1).saturating_sub(b), b)
}

pub(super) fn gcd(a: u64, b: u64) -> u128 {
    let short = u128::from(a.min(b));
    division(a.max(b), a.min(b)) + 100 * short * short
}

/// The products of words that make or read the decimal digits of `words` words.
pub(super) fn decimal(words: u64) -> u128 {
    let halvings = words.max(1).next_power_of_two().ilog2();
    product(words, words) * u128::from(halvings) / 4
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adr0158_i5_estimates() {
        assert_eq!(product(100, 31), 3100);
        assert_eq!(product(32, 32), 1024);
        assert_eq!(product(100, 33), 4 * 3072);
        assert_eq!(division(63, 32), 1024);
        assert_eq!(gcd(63, 32), 1024 + 100 * 1024);
        assert_eq!(decimal(64), 3072 * 6 / 4);
        assert_eq!(decimal(65), product(65, 65) * 7 / 4);
        assert_eq!(steps(4095, 0), 0);
        assert_eq!(steps(4095, 1), 1);
        assert_eq!(steps(0, 65537), 1024);
        assert_eq!(steps(u128::MAX, 1), u64::MAX);
    }
}
