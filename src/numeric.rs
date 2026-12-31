//! Exact arbitrary-precision `Nat <: Int <: Rat` numeric tower without floating point.
//!
//! A value has at most `2^32` bits. A calculation that can be long counts its work with a
//! [`WorkMeter`] before it starts, and an allocation that fails is an error (Emet ADR 0158).

use std::cmp::Ordering;
use std::fmt;

mod cost;
mod nat;
mod rat;
mod words;

pub use self::cost::{StepLimit, Unmetered, WorkMeter};
pub use self::nat::BigNat;
pub use self::rat::{BigRat, RatLimit, RoundedDecimal};

/// The largest number of bits of a `Nat`, of an `Int` without its sign, and of the parts of a
/// `Rat`.
pub const MAX_NUMERIC_BITS: u64 = 1 << 32;

/// The largest number of 64-bit words of a literal in the source and in `mcore-ir`.
pub const MAX_EXACT_INT_WORDS: usize = 65_536;

/// Errors arising from exact numeric parsing, division, or magnitude checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumericError {
    InvalidLiteral(String),
    DivisionByZero,
    NegativeExponent,
    /// The result has more than [`MAX_NUMERIC_BITS`] bits.
    MagnitudeLimitExceeded,
    /// A literal has more than [`MAX_EXACT_INT_WORDS`] words.
    LiteralTooLarge {
        digits: u64,
    },
    OutOfMemory,
    /// The calculation needs more steps than are left.
    WorkLimitExceeded,
}

impl NumericError {
    fn invalid_literal(raw: &str) -> Self {
        Self::InvalidLiteral(raw.to_owned())
    }

    /// The code of the diagnostic for this error in a running program.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::DivisionByZero => "E04103",
            Self::MagnitudeLimitExceeded => "E04104",
            Self::InvalidLiteral(_) | Self::NegativeExponent => "E02101",
            Self::LiteralTooLarge { .. } => "E09001",
            Self::OutOfMemory => "E04110",
            Self::WorkLimitExceeded => "E04100",
        }
    }

    /// How to change the program (Emet ADR 0186).
    pub(crate) const fn help(&self) -> Option<&'static str> {
        match self {
            Self::NegativeExponent => Some("write the base as a `Rat`, such as `2.0 ** k`"),
            _ => None,
        }
    }
}

impl fmt::Display for NumericError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLiteral(s) => write!(f, "invalid numeric literal: {s}"),
            Self::DivisionByZero => f.write_str("division or modulo by zero"),
            Self::NegativeExponent => f.write_str("negative exponent for Nat/Int power"),
            Self::MagnitudeLimitExceeded => f.write_str("numeric magnitude exceeds 2^32-bit bound"),
            Self::LiteralTooLarge { digits } => write!(
                f,
                "numeric literal is too large: {digits} digits (limit is below 2^{})",
                MAX_EXACT_INT_WORDS * 64
            ),
            Self::OutOfMemory => f.write_str("out of memory in a calculation on a large number"),
            Self::WorkLimitExceeded => {
                f.write_str("a calculation on a large number exceeds the step limit")
            }
        }
    }
}

impl std::error::Error for NumericError {}

/// Arbitrary-precision signed integer.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BigInt {
    neg: bool,
    mag: BigNat,
}

impl BigInt {
    /// Returns `0`.
    #[must_use]
    pub const fn zero() -> Self {
        Self::from_nat(BigNat::zero())
    }

    /// Returns `1`.
    #[must_use]
    pub const fn one() -> Self {
        Self::from_nat(BigNat::one())
    }

    /// Constructs a `BigInt` from a `BigNat`.
    #[must_use]
    pub const fn from_nat(mag: BigNat) -> Self {
        Self { neg: false, mag }
    }

    /// Constructs a `BigInt` from `i64`.
    #[must_use]
    pub const fn from_i64(n: i64) -> Self {
        Self {
            neg: n < 0,
            mag: BigNat::from_u64(n.unsigned_abs()),
        }
    }

    const fn normalized(neg: bool, mag: BigNat) -> Self {
        Self {
            neg: neg && !mag.is_zero(),
            mag,
        }
    }

    /// Parses an optionally signed decimal string.
    pub fn from_decimal(raw: &str, meter: &mut impl WorkMeter) -> Result<Self, NumericError> {
        let digits = raw.strip_prefix('-');
        let mag = BigNat::from_decimal(digits.unwrap_or(raw), meter)?;
        Ok(Self::normalized(digits.is_some(), mag))
    }

    /// The decimal digits, after `-` for a negative number.
    pub fn to_decimal(&self, meter: &mut impl WorkMeter) -> Result<String, NumericError> {
        let mut text = self.mag.to_decimal(meter)?;
        if self.neg {
            text.insert(0, '-');
        }
        Ok(text)
    }

    /// Returns `true` if `self == 0`.
    #[must_use]
    pub const fn is_zero(&self) -> bool {
        self.mag.is_zero()
    }

    /// Returns `true` if `self < 0`.
    #[must_use]
    pub const fn is_neg(&self) -> bool {
        self.neg
    }

    /// Returns the magnitude `|self|`.
    #[must_use]
    pub const fn magnitude(&self) -> &BigNat {
        &self.mag
    }

    /// Returns `-self`.
    #[must_use]
    pub fn negate(&self) -> Self {
        Self::normalized(!self.neg, self.mag.clone())
    }

    /// Returns `|self|`.
    #[must_use]
    pub fn abs(&self) -> BigNat {
        self.mag.clone()
    }

    /// Exports `(is_negative, little_endian_u64_words)`.
    #[must_use]
    pub fn to_sign_and_u64_words(&self) -> (bool, Vec<u64>) {
        (self.neg, self.mag.to_u64_words())
    }

    /// The order of the two values.
    pub fn checked_cmp(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Ordering, NumericError> {
        if self.neg == rhs.neg {
            self.mag.charge_comparison(&rhs.mag, meter)?;
        }
        Ok(self.cmp(rhs))
    }

    fn add_unbounded(&self, rhs: &Self, meter: &mut impl WorkMeter) -> Result<Self, NumericError> {
        if self.neg == rhs.neg {
            let sum = self.mag.add_unbounded(&rhs.mag, meter)?;
            return Ok(Self::normalized(self.neg, sum));
        }
        let (is_less, difference) = self.mag.difference(&rhs.mag, meter)?;
        Ok(Self::normalized(self.neg ^ is_less, difference))
    }

    /// The sum.
    pub fn checked_add(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let sum = self.add_unbounded(rhs, meter)?;
        sum.mag.check_limit()?;
        Ok(sum)
    }

    /// The difference.
    pub fn checked_sub(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        self.checked_add(&rhs.negate(), meter)
    }

    /// The product.
    pub fn checked_mul(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let mag = self.mag.checked_mul(&rhs.mag, meter)?;
        Ok(Self::normalized(self.neg ^ rhs.neg, mag))
    }

    /// Truncating division and remainder `(q, r)` satisfying `a = q * b + r`.
    pub fn div_rem_trunc(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<(Self, Self), NumericError> {
        let (quot, rem) = self.mag.div_rem(&rhs.mag, meter)?;
        Ok((
            Self::normalized(self.neg ^ rhs.neg, quot),
            Self::normalized(self.neg, rem),
        ))
    }

    /// Greatest common divisor, which is not negative.
    pub fn gcd(&self, rhs: &Self, meter: &mut impl WorkMeter) -> Result<Self, NumericError> {
        self.mag.gcd(&rhs.mag, meter).map(Self::from_nat)
    }

    /// Least common multiple, which is not negative.
    pub fn lcm(&self, rhs: &Self, meter: &mut impl WorkMeter) -> Result<Self, NumericError> {
        if self.is_zero() || rhs.is_zero() {
            return Ok(Self::zero());
        }
        let gcd = self.mag.gcd(&rhs.mag, meter)?;
        let part = self.mag.div_exact(&gcd, meter)?;
        part.checked_mul(&rhs.mag, meter).map(Self::from_nat)
    }

    /// Exponentiation by non-negative integer exponent.
    pub fn checked_pow(
        &self,
        exp: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if exp.is_neg() {
            return Err(NumericError::NegativeExponent);
        }
        let mag = self.mag.checked_pow(&exp.mag, meter)?;
        Ok(Self::normalized(self.neg && exp.mag.is_odd(), mag))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.neg, other.neg) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => self.mag.cmp(&other.mag),
            (true, true) => other.mag.cmp(&self.mag),
        }
    }
}

impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.neg { "-" } else { "" })?;
        write!(f, "{}", self.mag)
    }
}

/// Numeric tier in the `Nat <: Int <: Rat` hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NumericTier {
    Nat,
    Int,
    Rat,
}

/// A concrete runtime numeric value tagged with its numeric tier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NumericValue {
    Nat(BigNat),
    Int(BigInt),
    Rat(BigRat),
}

impl NumericValue {
    /// Returns the numeric tier of this value.
    #[must_use]
    pub const fn tier(&self) -> NumericTier {
        match self {
            Self::Nat(_) => NumericTier::Nat,
            Self::Int(_) => NumericTier::Int,
            Self::Rat(_) => NumericTier::Rat,
        }
    }

    /// Widens `Nat` or `Int` into `BigInt`.
    #[must_use]
    pub fn widen_to_int(&self) -> Option<BigInt> {
        match self {
            Self::Nat(n) => Some(BigInt::from_nat(n.clone())),
            Self::Int(i) => Some(i.clone()),
            Self::Rat(_) => None,
        }
    }

    /// Widens `Nat`, `Int`, or `Rat` into `BigRat`.
    #[must_use]
    pub fn widen_to_rat(&self) -> BigRat {
        match self {
            Self::Nat(n) => BigRat::from_nat(n.clone()),
            Self::Int(i) => BigRat::from_int(i.clone()),
            Self::Rat(r) => r.clone(),
        }
    }
}

impl NumericValue {
    fn integers(&self, rhs: &Self) -> Option<(BigInt, BigInt)> {
        self.widen_to_int().zip(rhs.widen_to_int())
    }

    /// The result `n` of two integers: a `Nat` when both are and it is not negative.
    fn of_integers(&self, rhs: &Self, n: BigInt) -> Self {
        if matches!((self, rhs), (Self::Nat(_), Self::Nat(_))) && !n.is_neg() {
            Self::Nat(n.mag)
        } else {
            Self::Int(n)
        }
    }

    /// The sum.
    pub fn checked_add(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if let Some((a, b)) = self.integers(rhs) {
            return Ok(self.of_integers(rhs, a.checked_add(&b, meter)?));
        }
        let (a, b) = (self.widen_to_rat(), rhs.widen_to_rat());
        a.checked_add(&b, meter).map(Self::Rat)
    }

    /// The difference. It is an `Int` when it is negative.
    pub fn checked_sub(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if let Some((a, b)) = self.integers(rhs) {
            return Ok(self.of_integers(rhs, a.checked_sub(&b, meter)?));
        }
        let (a, b) = (self.widen_to_rat(), rhs.widen_to_rat());
        a.checked_sub(&b, meter).map(Self::Rat)
    }

    /// The product.
    pub fn checked_mul(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        if let Some((a, b)) = self.integers(rhs) {
            return Ok(self.of_integers(rhs, a.checked_mul(&b, meter)?));
        }
        let (a, b) = (self.widen_to_rat(), rhs.widen_to_rat());
        a.checked_mul(&b, meter).map(Self::Rat)
    }

    /// The quotient, which is a `Rat`.
    pub fn checked_div(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let (a, b) = (self.widen_to_rat(), rhs.widen_to_rat());
        a.checked_div(&b, meter).map(Self::Rat)
    }

    /// The remainder of the division that rounds towards `0`.
    pub fn checked_rem(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let (a, b) = self
            .integers(rhs)
            .ok_or_else(|| NumericError::invalid_literal("`%` requires Nat or Int operands"))?;
        Ok(self.of_integers(rhs, a.div_rem_trunc(&b, meter)?.1))
    }

    /// The power.
    pub fn checked_pow(
        &self,
        exp: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let n = exp
            .widen_to_int()
            .ok_or_else(|| NumericError::invalid_literal("exponent must be integer"))?;
        match self {
            Self::Rat(base) => base.checked_pow(&n, meter).map(Self::Rat),
            Self::Nat(base) => {
                let power = BigInt::from_nat(base.clone()).checked_pow(&n, meter)?;
                Ok(self.of_integers(exp, power))
            }
            Self::Int(base) => base.checked_pow(&n, meter).map(Self::Int),
        }
    }

    /// The order of the two values.
    pub fn checked_cmp(
        &self,
        rhs: &Self,
        meter: &mut impl WorkMeter,
    ) -> Result<Ordering, NumericError> {
        match (self.widen_to_int(), rhs.widen_to_int()) {
            (Some(a), Some(b)) => a.checked_cmp(&b, meter),
            _ => self.widen_to_rat().checked_cmp(&rhs.widen_to_rat(), meter),
        }
    }
}

impl Ord for NumericValue {
    fn cmp(&self, other: &Self) -> Ordering {
        self.widen_to_rat().cmp(&other.widen_to_rat())
    }
}

impl PartialOrd for NumericValue {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The value of a literal in the source. A literal with more than [`MAX_EXACT_INT_WORDS`]
/// words is an error, which its digits and its exponent show before the value is made.
pub fn parse_numeric_literal(raw: &str) -> Result<NumericValue, NumericError> {
    if raw.contains(['.', 'e']) {
        BigRat::from_literal(raw).map(NumericValue::Rat)
    } else {
        parse_nat_literal(raw).map(NumericValue::Nat)
    }
}

/// The same as [`parse_numeric_literal`], for a literal of a `Nat`.
pub fn parse_nat_literal(raw: &str) -> Result<BigNat, NumericError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NumericError::invalid_literal(raw));
    }
    let digits = raw.trim_start_matches('0');
    let count = digits.len() as u64;
    check_literal_digits(count)?;
    let value = BigNat::from_digits(digits, &mut Unmetered)?;
    check_literal_value(&value, count)?;
    Ok(value)
}

/// Checks a literal with `digits` digits before its value is made.
const fn check_literal_digits(digits: u64) -> Result<(), NumericError> {
    /// The number of digits of `2^4194304`.
    const MAX_DIGITS: u64 = 1_262_612;
    if digits > MAX_DIGITS {
        return Err(NumericError::LiteralTooLarge { digits });
    }
    Ok(())
}

fn check_literal_value(value: &BigNat, digits: u64) -> Result<(), NumericError> {
    if value.words().len() > MAX_EXACT_INT_WORDS {
        return Err(NumericError::LiteralTooLarge { digits });
    }
    Ok(())
}

/// Core types used for `Nat <: Int <: Rat` widening and static checking.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CoreType {
    Nat,
    Int,
    Rat,
    Bool,
    Unit,
    Char,
    String,
    Symbol,
    List(Box<CoreType>),
    Maybe(Box<CoreType>),
    Tuple(Vec<CoreType>),
    Fun(Box<CoreType>, Box<CoreType>),
    Lazy(Box<CoreType>),
    Named(String, Vec<CoreType>),
    Var(String),
}

impl CoreType {
    /// Returns the numeric tier if this is `Nat`, `Int`, or `Rat`.
    #[must_use]
    pub const fn numeric_tier(&self) -> Option<NumericTier> {
        match self {
            Self::Nat => Some(NumericTier::Nat),
            Self::Int => Some(NumericTier::Int),
            Self::Rat => Some(NumericTier::Rat),
            _ => None,
        }
    }

    /// Unwraps `Lazy(t)` to its underlying value type.
    #[must_use]
    pub fn unlazy(&self) -> &Self {
        match self {
            Self::Lazy(inner) => inner.unlazy(),
            other => other,
        }
    }
}

impl fmt::Display for CoreType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nat => f.write_str("Nat"),
            Self::Int => f.write_str("Int"),
            Self::Rat => f.write_str("Rat"),
            Self::Bool => f.write_str("Bool"),
            Self::Unit => f.write_str("Unit"),
            Self::Char => f.write_str("Char"),
            Self::String => f.write_str("String"),
            Self::Symbol => f.write_str("Symbol"),
            Self::List(a) => write!(f, "List {a}"),
            Self::Maybe(a) => write!(f, "Maybe {a}"),
            Self::Tuple(elems) => {
                f.write_str("(")?;
                for (i, e) in elems.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{e}")?;
                }
                f.write_str(")")
            }
            Self::Fun(p, r) => write!(f, "({p} -> {r})"),
            Self::Lazy(t) => write!(f, "lazy {t}"),
            Self::Named(name, args) => {
                f.write_str(name)?;
                for a in args {
                    write!(f, " {a}")?;
                }
                Ok(())
            }
            Self::Var(v) => f.write_str(v),
        }
    }
}

/// Checks whether `sub` is a subtype of `sup` under `Nat <: Int <: Rat` and covariant containers.
#[must_use]
pub fn is_subtype(sub: &CoreType, sup: &CoreType) -> bool {
    let sub = sub.unlazy();
    let sup = sup.unlazy();
    if sub == sup {
        return true;
    }
    match (sub, sup) {
        (CoreType::Nat, CoreType::Int | CoreType::Rat) | (CoreType::Int, CoreType::Rat) => true,
        (CoreType::List(a), CoreType::List(b)) => is_subtype(a, b),
        (CoreType::Maybe(a), CoreType::Maybe(b)) => is_subtype(a, b),
        (CoreType::Tuple(xs), CoreType::Tuple(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| is_subtype(x, y))
        }
        (CoreType::Fun(p1, r1), CoreType::Fun(p2, r2)) => is_subtype(p2, p1) && is_subtype(r1, r2),
        (CoreType::Named(n1, a1), CoreType::Named(n2, a2)) => {
            n1 == n2
                && a1.len() == a2.len()
                && a1.iter().zip(a2.iter()).all(|(x, y)| is_subtype(x, y))
        }
        _ => false,
    }
}

/// Joins two numeric tiers to their least upper bound in `Nat <: Int <: Rat`.
#[must_use]
pub fn join_numeric_tier(a: NumericTier, b: NumericTier) -> NumericTier {
    match (a, b) {
        (NumericTier::Rat, _) | (_, NumericTier::Rat) => NumericTier::Rat,
        (NumericTier::Int, _) | (_, NumericTier::Int) => NumericTier::Int,
        (NumericTier::Nat, NumericTier::Nat) => NumericTier::Nat,
    }
}

#[cfg(test)]
mod tests;
