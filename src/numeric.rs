//! Exact arbitrary-precision `Nat <: Int <: Rat` numeric tower without floating point.
//!
//! Implements `BigNat`, `BigInt`, and normalized `BigRat` arithmetic, strict
//! literal parsing, magnitude bounds (`< 2^4096`), and covariant subtype checks.

use std::cmp::Ordering;
use std::fmt;

/// Maximum bit width allowed for integer numerators and denominators (`< 2^4096`).
pub const MAX_NUMERIC_BITS: usize = 4096;

/// Errors arising from exact numeric parsing, division, or magnitude checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NumericError {
    InvalidLiteral(String),
    DivisionByZero,
    NegativeExponent,
    MagnitudeLimitExceeded,
}

impl fmt::Display for NumericError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLiteral(s) => write!(f, "invalid numeric literal: {s}"),
            Self::DivisionByZero => f.write_str("division or modulo by zero"),
            Self::NegativeExponent => f.write_str("negative exponent for Nat/Int power"),
            Self::MagnitudeLimitExceeded => {
                write!(f, "numeric magnitude exceeds {MAX_NUMERIC_BITS}-bit bound")
            }
        }
    }
}

impl std::error::Error for NumericError {}

/// Arbitrary-precision non-negative integer stored as little-endian base-$2^{32}$ limbs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BigNat {
    limbs: Vec<u32>,
}

impl BigNat {
    /// Returns `0`.
    #[must_use]
    pub const fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    /// Returns `1`.
    #[must_use]
    pub fn one() -> Self {
        Self { limbs: vec![1] }
    }

    /// Constructs a `BigNat` from a `u64`.
    #[must_use]
    pub fn from_u64(n: u64) -> Self {
        let mut out = Self {
            limbs: vec![n as u32, (n >> 32) as u32],
        };
        out.normalize();
        out
    }

    /// Parses an unsigned decimal digit string (`[0-9]+`).
    pub fn from_decimal(raw: &str) -> Result<Self, NumericError> {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(NumericError::InvalidLiteral(raw.to_owned()));
        }
        let mut acc = Self::zero();
        for chunk in raw.as_bytes().chunks(9) {
            let mut factor: u32 = 1;
            let mut part: u32 = 0;
            for &b in chunk {
                factor *= 10;
                part = part * 10 + u32::from(b - b'0');
            }
            acc = acc.mul_u32(factor);
            acc = acc.add_u32(part);
        }
        acc.check_limit()?;
        Ok(acc)
    }

    /// Returns `true` if `self == 0`.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    /// Returns `true` if `self == 1`.
    #[must_use]
    pub fn is_one(&self) -> bool {
        self.limbs.len() == 1 && self.limbs[0] == 1
    }

    /// Returns the number of bits needed to represent `self` (`0` for zero).
    #[must_use]
    pub fn bit_len(&self) -> usize {
        let Some(&top) = self.limbs.last() else {
            return 0;
        };
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize)
    }

    /// Converts to `u64` if `self <= u64::MAX`.
    #[must_use]
    pub fn to_u64(&self) -> Option<u64> {
        match self.limbs.len() {
            0 => Some(0),
            1 => Some(u64::from(self.limbs[0])),
            2 => Some(u64::from(self.limbs[0]) | (u64::from(self.limbs[1]) << 32)),
            _ => None,
        }
    }

    /// Exports little-endian base-`2^64` words with trailing zeros trimmed.
    #[must_use]
    pub fn to_u64_words(&self) -> Vec<u64> {
        let mut words: Vec<u64> = self
            .limbs
            .chunks(2)
            .map(|c| {
                let lo = u64::from(c[0]);
                let hi = u64::from(*c.get(1).unwrap_or(&0));
                lo | (hi << 32)
            })
            .collect();
        while words.last() == Some(&0) {
            words.pop();
        }
        words
    }

    /// Checks whether `self` fits within [`MAX_NUMERIC_BITS`] (`< 2^4096`).
    pub fn check_limit(&self) -> Result<(), NumericError> {
        if self.bit_len() > MAX_NUMERIC_BITS {
            Err(NumericError::MagnitudeLimitExceeded)
        } else {
            Ok(())
        }
    }

    fn normalize(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn bit_at(&self, idx: usize) -> bool {
        let limb_idx = idx / 32;
        let bit_idx = idx % 32;
        self.limbs
            .get(limb_idx)
            .is_some_and(|&limb| ((limb >> bit_idx) & 1) != 0)
    }

    fn set_bit(&mut self, idx: usize) {
        let limb_idx = idx / 32;
        let bit_idx = idx % 32;
        if limb_idx >= self.limbs.len() {
            self.limbs.resize(limb_idx + 1, 0);
        }
        self.limbs[limb_idx] |= 1u32 << bit_idx;
    }

    fn shl1_add_bit(&mut self, bit: bool) {
        let mut carry = u32::from(bit);
        for limb in &mut self.limbs {
            let next_carry = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next_carry;
        }
        if carry != 0 {
            self.limbs.push(carry);
        }
    }

    fn add_u32(&self, rhs: u32) -> Self {
        if rhs == 0 {
            return self.clone();
        }
        let mut out = self.limbs.clone();
        let mut carry = u64::from(rhs);
        for limb in &mut out {
            let sum = u64::from(*limb) + carry;
            *limb = sum as u32;
            carry = sum >> 32;
            if carry == 0 {
                break;
            }
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    fn mul_u32(&self, rhs: u32) -> Self {
        if self.is_zero() || rhs == 0 {
            return Self::zero();
        }
        let mut out = Vec::with_capacity(self.limbs.len() + 1);
        let mut carry: u64 = 0;
        let rhs64 = u64::from(rhs);
        for &limb in &self.limbs {
            let prod = u64::from(limb) * rhs64 + carry;
            out.push(prod as u32);
            carry = prod >> 32;
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    fn div_rem_u32(&self, rhs: u32) -> (Self, u32) {
        let mut q = vec![0u32; self.limbs.len()];
        let mut rem: u64 = 0;
        let rhs64 = u64::from(rhs);
        for (idx, &limb) in self.limbs.iter().enumerate().rev() {
            let cur = (rem << 32) | u64::from(limb);
            q[idx] = (cur / rhs64) as u32;
            rem = cur % rhs64;
        }
        let mut quot = Self { limbs: q };
        quot.normalize();
        (quot, rem as u32)
    }

    /// Exact addition without bit limit enforcement.
    #[must_use]
    pub fn add(&self, rhs: &Self) -> Self {
        let len = self.limbs.len().max(rhs.limbs.len());
        let mut out = Vec::with_capacity(len + 1);
        let mut carry: u64 = 0;
        for i in 0..len {
            let a = u64::from(self.limbs.get(i).copied().unwrap_or(0));
            let b = u64::from(rhs.limbs.get(i).copied().unwrap_or(0));
            let sum = a + b + carry;
            out.push(sum as u32);
            carry = sum >> 32;
        }
        if carry != 0 {
            out.push(carry as u32);
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    /// Checked addition enforcing [`MAX_NUMERIC_BITS`].
    pub fn checked_add(&self, rhs: &Self) -> Result<Self, NumericError> {
        let res = self.add(rhs);
        res.check_limit()?;
        Ok(res)
    }

    /// Returns `Some(self - rhs)` when `self >= rhs`, or `None` otherwise.
    #[must_use]
    pub fn sub_nonneg(&self, rhs: &Self) -> Option<Self> {
        if self < rhs {
            return None;
        }
        let mut out = Vec::with_capacity(self.limbs.len());
        let mut borrow: i64 = 0;
        for (i, &limb) in self.limbs.iter().enumerate() {
            let a = i64::from(limb);
            let b = i64::from(rhs.limbs.get(i).copied().unwrap_or(0));
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            out.push(diff as u32);
        }
        let mut res = Self { limbs: out };
        res.normalize();
        Some(res)
    }

    /// Exact multiplication without bit limit enforcement.
    #[must_use]
    pub fn mul(&self, rhs: &Self) -> Self {
        if self.is_zero() || rhs.is_zero() {
            return Self::zero();
        }
        let mut out = vec![0u32; self.limbs.len() + rhs.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry: u64 = 0;
            let a64 = u64::from(a);
            for (j, &b) in rhs.limbs.iter().enumerate() {
                let prod = a64 * u64::from(b) + u64::from(out[i + j]) + carry;
                out[i + j] = prod as u32;
                carry = prod >> 32;
            }
            out[i + rhs.limbs.len()] = carry as u32;
        }
        let mut res = Self { limbs: out };
        res.normalize();
        res
    }

    /// Checked multiplication enforcing [`MAX_NUMERIC_BITS`].
    pub fn checked_mul(&self, rhs: &Self) -> Result<Self, NumericError> {
        let res = self.mul(rhs);
        res.check_limit()?;
        Ok(res)
    }

    /// Exact Euclidean division `(quotient, remainder)`.
    pub fn div_rem(&self, rhs: &Self) -> Result<(Self, Self), NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if self < rhs {
            return Ok((Self::zero(), self.clone()));
        }
        if rhs.limbs.len() == 1 {
            let (q, r) = self.div_rem_u32(rhs.limbs[0]);
            return Ok((q, Self::from_u64(u64::from(r))));
        }
        let mut q = Self::zero();
        let mut r = Self::zero();
        for bit_idx in (0..self.bit_len()).rev() {
            r.shl1_add_bit(self.bit_at(bit_idx));
            if &r >= rhs {
                r = r.sub_nonneg(rhs).expect("r >= rhs");
                q.set_bit(bit_idx);
            }
        }
        q.normalize();
        r.normalize();
        Ok((q, r))
    }

    /// Greatest common divisor.
    #[must_use]
    pub fn gcd(&self, other: &Self) -> Self {
        let mut a = self.clone();
        let mut b = other.clone();
        while !b.is_zero() {
            let (_, r) = a.div_rem(&b).expect("b is non-zero");
            a = b;
            b = r;
        }
        a
    }

    /// Exponentiation by squaring enforcing [`MAX_NUMERIC_BITS`].
    pub fn checked_pow(&self, exp: &Self) -> Result<Self, NumericError> {
        if exp.is_zero() {
            return Ok(Self::one());
        }
        if self.is_zero() {
            return Ok(Self::zero());
        }
        if self.is_one() {
            return Ok(Self::one());
        }
        let Some(mut e) = exp.to_u64() else {
            return Err(NumericError::MagnitudeLimitExceeded);
        };
        let mut base = self.clone();
        let mut acc = Self::one();
        while e > 0 {
            if e & 1 == 1 {
                acc = acc.checked_mul(&base)?;
            }
            e >>= 1;
            if e > 0 {
                base = base.checked_mul(&base)?;
            }
        }
        Ok(acc)
    }
}

impl Ord for BigNat {
    fn cmp(&self, other: &Self) -> Ordering {
        self.limbs.len().cmp(&other.limbs.len()).then_with(|| {
            for (a, b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
                match a.cmp(b) {
                    Ordering::Equal => {}
                    ord => return ord,
                }
            }
            Ordering::Equal
        })
    }
}

impl PartialOrd for BigNat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BigNat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_zero() {
            return f.write_str("0");
        }
        let mut cur = self.clone();
        let mut chunks = Vec::new();
        while !cur.is_zero() {
            let (q, rem) = cur.div_rem_u32(1_000_000_000);
            chunks.push(rem);
            cur = q;
        }
        if let Some(&top) = chunks.last() {
            write!(f, "{top}")?;
            for &c in chunks[..chunks.len() - 1].iter().rev() {
                write!(f, "{c:09}")?;
            }
        }
        Ok(())
    }
}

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
        Self {
            neg: false,
            mag: BigNat::zero(),
        }
    }

    /// Returns `1`.
    #[must_use]
    pub fn one() -> Self {
        Self {
            neg: false,
            mag: BigNat::one(),
        }
    }

    /// Constructs a `BigInt` from a `BigNat`.
    #[must_use]
    pub const fn from_nat(mag: BigNat) -> Self {
        Self { neg: false, mag }
    }

    /// Constructs a `BigInt` from `i64`.
    #[must_use]
    pub fn from_i64(n: i64) -> Self {
        let neg = n < 0;
        let mag = BigNat::from_u64(n.unsigned_abs());
        Self::normalized(neg, mag)
    }

    /// Parses an optionally signed decimal string.
    pub fn from_decimal(raw: &str) -> Result<Self, NumericError> {
        if let Some(rest) = raw.strip_prefix('-') {
            let mag = BigNat::from_decimal(rest)?;
            Ok(Self::normalized(true, mag))
        } else {
            let mag = BigNat::from_decimal(raw)?;
            Ok(Self::normalized(false, mag))
        }
    }

    fn normalized(neg: bool, mag: BigNat) -> Self {
        if mag.is_zero() {
            Self::zero()
        } else {
            Self { neg, mag }
        }
    }

    /// Returns `true` if `self == 0`.
    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.mag.is_zero()
    }

    /// Returns `true` if `self < 0`.
    #[must_use]
    pub const fn is_neg(&self) -> bool {
        self.neg
    }

    /// Returns the non-negative magnitude.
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
        if self.is_zero() {
            (false, Vec::new())
        } else {
            (self.neg, self.mag.to_u64_words())
        }
    }

    /// Exact addition without bit limit enforcement.
    #[must_use]
    pub fn add(&self, rhs: &Self) -> Self {
        if self.neg == rhs.neg {
            Self::normalized(self.neg, self.mag.add(&rhs.mag))
        } else if self.mag >= rhs.mag {
            Self::normalized(
                self.neg,
                self.mag.sub_nonneg(&rhs.mag).expect("self >= rhs"),
            )
        } else {
            Self::normalized(rhs.neg, rhs.mag.sub_nonneg(&self.mag).expect("rhs > self"))
        }
    }

    /// Checked addition enforcing [`MAX_NUMERIC_BITS`].
    pub fn checked_add(&self, rhs: &Self) -> Result<Self, NumericError> {
        let res = self.add(rhs);
        res.mag.check_limit()?;
        Ok(res)
    }

    /// Checked subtraction enforcing [`MAX_NUMERIC_BITS`].
    pub fn checked_sub(&self, rhs: &Self) -> Result<Self, NumericError> {
        self.checked_add(&rhs.negate())
    }

    /// Exact multiplication without bit limit enforcement.
    #[must_use]
    pub fn mul(&self, rhs: &Self) -> Self {
        Self::normalized(self.neg ^ rhs.neg, self.mag.mul(&rhs.mag))
    }

    /// Checked multiplication enforcing [`MAX_NUMERIC_BITS`].
    pub fn checked_mul(&self, rhs: &Self) -> Result<Self, NumericError> {
        let res = self.mul(rhs);
        res.mag.check_limit()?;
        Ok(res)
    }

    /// Truncating division and remainder `(q, r)` satisfying `a = q * b + r`.
    pub fn div_rem_trunc(&self, rhs: &Self) -> Result<(Self, Self), NumericError> {
        let (q_mag, r_mag) = self.mag.div_rem(&rhs.mag)?;
        let q = Self::normalized(self.neg ^ rhs.neg, q_mag);
        let r = Self::normalized(self.neg, r_mag);
        Ok((q, r))
    }

    /// Exponentiation by non-negative integer exponent.
    pub fn checked_pow(&self, exp: &Self) -> Result<Self, NumericError> {
        if exp.is_neg() {
            return Err(NumericError::NegativeExponent);
        }
        let mag = self.mag.checked_pow(&exp.mag)?;
        let is_odd = exp.mag.limbs.first().is_some_and(|l| l & 1 == 1);
        Ok(Self::normalized(self.neg && is_odd, mag))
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
        if self.neg {
            f.write_str("-")?;
        }
        write!(f, "{}", self.mag)
    }
}

/// Exact normalized rational number `num / den` (`den > 0`, `gcd(|num|, den) == 1`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BigRat {
    num: BigInt,
    den: BigNat,
}

impl BigRat {
    /// Returns `0`.
    #[must_use]
    pub fn zero() -> Self {
        Self {
            num: BigInt::zero(),
            den: BigNat::one(),
        }
    }

    /// Returns `1`.
    #[must_use]
    pub fn one() -> Self {
        Self {
            num: BigInt::one(),
            den: BigNat::one(),
        }
    }

    /// Constructs a normalized `BigRat` from numerator and denominator.
    pub fn new(num: BigInt, den: BigNat) -> Result<Self, NumericError> {
        if den.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        if num.is_zero() {
            return Ok(Self::zero());
        }
        let g = num.mag.gcd(&den);
        let (n_mag, _) = num.mag.div_rem(&g)?;
        let (d_mag, _) = den.div_rem(&g)?;
        n_mag.check_limit()?;
        d_mag.check_limit()?;
        Ok(Self {
            num: BigInt::normalized(num.neg, n_mag),
            den: d_mag,
        })
    }

    /// Returns the value as a `BigInt` when it is integral (denominator `1`).
    #[must_use]
    pub fn to_integer(&self) -> Option<BigInt> {
        self.den.is_one().then(|| self.num.clone())
    }

    /// Formats the value as an Emet `Rat` literal (`1.5`, `-0.25`, `2.0`).
    ///
    /// Falls back to `num/den` when the denominator has a prime factor other
    /// than 2 and 5, because no finite decimal literal exists then.
    #[must_use]
    pub fn to_decimal_string(&self) -> String {
        let strip = |mut n: BigNat, p: u64| -> (BigNat, usize) {
            let pn = BigNat::from_u64(p);
            let mut count = 0usize;
            while let Ok((q, r)) = n.div_rem(&pn) {
                if !r.is_zero() || n.is_zero() {
                    break;
                }
                n = q;
                count += 1;
            }
            (n, count)
        };
        let (rest, twos) = strip(self.den.clone(), 2);
        let (rest, fives) = strip(rest, 5);
        if !rest.is_one() {
            return self.to_string();
        }
        let digits = twos.max(fives).max(1);
        let pow10 = (0..digits).fold(BigNat::one(), |acc, _| acc.mul(&BigNat::from_u64(10)));
        let Ok((factor, _)) = pow10.div_rem(&self.den) else {
            return self.to_string();
        };
        let scaled = self.num.mag.mul(&factor).to_string();
        let padded = format!("{scaled:0>width$}", width = digits + 1);
        let (int_part, frac_part) = padded.split_at(padded.len() - digits);
        let sign = if self.num.neg { "-" } else { "" };
        format!("{sign}{int_part}.{frac_part}")
    }

    /// Widens a `BigInt` to `BigRat`.
    #[must_use]
    pub fn from_int(num: BigInt) -> Self {
        Self {
            num,
            den: BigNat::one(),
        }
    }

    /// Widens a `BigNat` to `BigRat`.
    #[must_use]
    pub fn from_nat(num: BigNat) -> Self {
        Self::from_int(BigInt::from_nat(num))
    }

    /// Parses an exact `Rat` literal (`[0-9]+(\.[0-9]+)?(e[+-]?[0-9]+)?` with `.` or `e`).
    ///
    /// Rejects leading dots (`.5`), trailing dots (`1.`), and uppercase `E` (`1E3`).
    pub fn from_literal(raw: &str) -> Result<Self, NumericError> {
        let (mantissa, exp_part) = match raw.find('e') {
            Some(idx) => {
                if raw.contains('E') {
                    return Err(NumericError::InvalidLiteral(raw.to_owned()));
                }
                (&raw[..idx], Some(&raw[idx + 1..]))
            }
            None => {
                if raw.contains('E') {
                    return Err(NumericError::InvalidLiteral(raw.to_owned()));
                }
                (raw, None)
            }
        };

        let (int_digits, frac_digits) = match mantissa.find('.') {
            Some(dot_idx) => {
                let left = &mantissa[..dot_idx];
                let right = &mantissa[dot_idx + 1..];
                if left.is_empty()
                    || right.is_empty()
                    || !left.bytes().all(|b| b.is_ascii_digit())
                    || !right.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(NumericError::InvalidLiteral(raw.to_owned()));
                }
                (left, right)
            }
            None => {
                if mantissa.is_empty() || !mantissa.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(NumericError::InvalidLiteral(raw.to_owned()));
                }
                (mantissa, "")
            }
        };

        let mut exp_val: i64 = 0;
        if let Some(exp_str) = exp_part {
            if exp_str.is_empty() {
                return Err(NumericError::InvalidLiteral(raw.to_owned()));
            }
            let (neg_exp, exp_digits) = if let Some(rest) = exp_str.strip_prefix('-') {
                (true, rest)
            } else if let Some(rest) = exp_str.strip_prefix('+') {
                (false, rest)
            } else {
                (false, exp_str)
            };
            if exp_digits.is_empty() || !exp_digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(NumericError::InvalidLiteral(raw.to_owned()));
            }
            let abs_exp: i64 = exp_digits
                .parse()
                .map_err(|_| NumericError::MagnitudeLimitExceeded)?;
            exp_val = if neg_exp { -abs_exp } else { abs_exp };
        }

        let mut combined_digits = String::with_capacity(int_digits.len() + frac_digits.len());
        combined_digits.push_str(int_digits);
        combined_digits.push_str(frac_digits);
        let num_nat = BigNat::from_decimal(&combined_digits)?;
        let total_exp = exp_val
            .checked_sub(frac_digits.len() as i64)
            .ok_or(NumericError::MagnitudeLimitExceeded)?;

        if total_exp >= 0 {
            let pow10 = BigNat::from_u64(10).checked_pow(&BigNat::from_u64(total_exp as u64))?;
            let scaled = num_nat.checked_mul(&pow10)?;
            Ok(Self::from_nat(scaled))
        } else {
            let pow10 = BigNat::from_u64(10).checked_pow(&BigNat::from_u64((-total_exp) as u64))?;
            Self::new(BigInt::from_nat(num_nat), pow10)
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
    pub fn is_zero(&self) -> bool {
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

    /// Exact addition.
    pub fn checked_add(&self, rhs: &Self) -> Result<Self, NumericError> {
        let lhs_scaled = self.num.mul(&BigInt::from_nat(rhs.den.clone()));
        let rhs_scaled = rhs.num.mul(&BigInt::from_nat(self.den.clone()));
        let num = lhs_scaled.add(&rhs_scaled);
        let den = self.den.mul(&rhs.den);
        Self::new(num, den)
    }

    /// Exact subtraction.
    pub fn checked_sub(&self, rhs: &Self) -> Result<Self, NumericError> {
        self.checked_add(&rhs.negate())
    }

    /// Exact multiplication.
    pub fn checked_mul(&self, rhs: &Self) -> Result<Self, NumericError> {
        let num = self.num.mul(&rhs.num);
        let den = self.den.mul(&rhs.den);
        Self::new(num, den)
    }

    /// Exact division.
    pub fn checked_div(&self, rhs: &Self) -> Result<Self, NumericError> {
        if rhs.is_zero() {
            return Err(NumericError::DivisionByZero);
        }
        let recip_num = if rhs.num.is_neg() {
            BigInt::normalized(true, rhs.den.clone())
        } else {
            BigInt::from_nat(rhs.den.clone())
        };
        let recip_den = rhs.num.abs();
        let num = self.num.mul(&recip_num);
        let den = self.den.mul(&recip_den);
        Self::new(num, den)
    }

    /// Exact integer exponentiation (supporting negative integer exponents).
    pub fn checked_pow(&self, exp: &BigInt) -> Result<Self, NumericError> {
        if exp.is_zero() {
            return Ok(Self::one());
        }
        let abs_exp = exp.abs();
        if exp.is_neg() {
            if self.is_zero() {
                return Err(NumericError::DivisionByZero);
            }
            let new_num = if self.num.is_neg() {
                BigInt::normalized(true, self.den.clone())
            } else {
                BigInt::from_nat(self.den.clone())
            };
            let new_den = self.num.abs();
            let n = new_num.checked_pow(&BigInt::from_nat(abs_exp.clone()))?;
            let d = new_den.checked_pow(&abs_exp)?;
            Self::new(n, d)
        } else {
            let n = self.num.checked_pow(exp)?;
            let d = self.den.checked_pow(&abs_exp)?;
            Self::new(n, d)
        }
    }
}

impl Ord for BigRat {
    fn cmp(&self, other: &Self) -> Ordering {
        let lhs = self.num.mul(&BigInt::from_nat(other.den.clone()));
        let rhs = other.num.mul(&BigInt::from_nat(self.den.clone()));
        lhs.cmp(&rhs)
    }
}

impl PartialOrd for BigRat {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for BigRat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.den.is_one() {
            write!(f, "{}", self.num)
        } else {
            write!(f, "{}/{}", self.num, self.den)
        }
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

/// Parses a strict `Nat` (`[0-9]+`) or `Rat` (`[0-9]+(\.[0-9]+)?(e[+-]?[0-9]+)?`) literal.
pub fn parse_numeric_literal(raw: &str) -> Result<NumericValue, NumericError> {
    if raw.is_empty() {
        return Err(NumericError::InvalidLiteral(raw.to_owned()));
    }
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        Ok(NumericValue::Nat(BigNat::from_decimal(raw)?))
    } else if raw.contains('.') || raw.contains('e') {
        Ok(NumericValue::Rat(BigRat::from_literal(raw)?))
    } else {
        Err(NumericError::InvalidLiteral(raw.to_owned()))
    }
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
mod tests {
    use super::*;

    #[test]
    fn big_arithmetic_and_literals() {
        let a = BigNat::from_decimal("100000000000000000000").unwrap();
        let b = BigNat::from_decimal("99999999999999999999").unwrap();
        assert_eq!(a.add(&b).to_string(), "199999999999999999999");
        assert_eq!(a.sub_nonneg(&b).unwrap().to_string(), "1");

        let (q, r) = a.div_rem(&BigNat::from_u64(3)).unwrap();
        assert_eq!(q.mul(&BigNat::from_u64(3)).add(&r), a, "division invariant");

        let r1 = BigRat::from_literal("0.1").unwrap();
        let r2 = BigRat::from_literal("0.2").unwrap();
        assert_eq!(r1.checked_add(&r2).unwrap().to_string(), "3/10");
        assert_eq!(BigRat::from_literal("2.5e2").unwrap().to_string(), "250");
        assert!(BigRat::from_literal(".5").is_err());
        assert!(BigRat::from_literal("1.").is_err());
        assert!(BigRat::from_literal("1E3").is_err());
    }
}
