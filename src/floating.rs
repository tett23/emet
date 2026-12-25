//! Binary floating-point numbers (Emet ADR 0146).
//!
//! The type checker, the evaluator, and the mSSA VM share these functions, so that a number
//! is rounded, shown, and read in the same way in all of them.

use std::cmp::Ordering;

use crate::numeric::{
    BigInt, BigNat, BigRat, NumericError, NumericValue, StepLimit, Unmetered, WorkMeter,
};
use crate::syntax::{BinOp, Expr, FloatWidth};

/// The steps for the exact value of a literal, as in `Double.fromRational (1 / 3)`.
const LITERAL_STEPS: u64 = 1 << 17;

impl FloatWidth {
    /// The width of the type `name`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Float" => Some(Self::F32),
            "Double" => Some(Self::F64),
            _ => None,
        }
    }

    /// The name of the type.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::F32 => "Float",
            Self::F64 => "Double",
        }
    }

    /// The number of bits of a significand.
    const fn precision(self) -> u64 {
        match self {
            Self::F32 => 24,
            Self::F64 => 53,
        }
    }

    /// The exponent of the last bit of the smallest number.
    const fn min_exponent(self) -> i64 {
        match self {
            Self::F32 => -149,
            Self::F64 => -1074,
        }
    }

    /// The largest finite number is less than two to this power.
    const fn max_exponent(self) -> i64 {
        match self {
            Self::F32 => 128,
            Self::F64 => 1024,
        }
    }
}

impl std::fmt::Display for FloatWidth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// The bits of a `Float`. All NaN are one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FloatBits(u32);

impl FloatBits {
    #[must_use]
    pub fn new(x: f32) -> Self {
        Self(if x.is_nan() { f32::NAN } else { x }.to_bits())
    }

    #[must_use]
    pub const fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}

/// The bits of a `Double`. All NaN are one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DoubleBits(u64);

impl DoubleBits {
    #[must_use]
    pub fn new(x: f64) -> Self {
        Self(if x.is_nan() { f64::NAN } else { x }.to_bits())
    }

    #[must_use]
    pub const fn get(self) -> f64 {
        f64::from_bits(self.0)
    }
}

/// A number of one of the two types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Floating {
    Float(FloatBits),
    Double(DoubleBits),
}

impl Floating {
    /// The number `x`, which the type `width` has.
    fn exact(width: FloatWidth, x: f64) -> Self {
        match width {
            // The conversion does not round.
            FloatWidth::F32 => (x as f32).into(),
            FloatWidth::F64 => x.into(),
        }
    }

    /// The exact number `n`, rounded once.
    pub(crate) fn from_rat(
        width: FloatWidth,
        n: &BigRat,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let rounded = round(width, n.numerator(), n.denominator(), meter)?;
        Ok(Self::exact(width, rounded))
    }

    /// Reads the text that `show` writes, and the other forms that GHC reads.
    pub(crate) fn read(width: FloatWidth, text: &str) -> Option<Self> {
        let mut text = text.trim();
        while let Some(inner) = text.strip_prefix('(') {
            text = inner.strip_suffix(')')?.trim();
        }
        let (text, negative) = match text.strip_prefix('-') {
            Some(rest) => (rest.trim_start(), true),
            None => (text, false),
        };
        let number = match text {
            "NaN" => Self::exact(width, f64::NAN),
            "Infinity" => Self::exact(width, f64::INFINITY),
            _ => match integer_with_base(text) {
                Some(n) => Self::from_rat(width, &BigRat::from_nat(n?), &mut Unmetered).ok()?,
                // `parse` rounds once to the nearest number.
                None if is_decimal(text) => match width {
                    FloatWidth::F32 => text.parse::<f32>().ok()?.into(),
                    FloatWidth::F64 => text.parse::<f64>().ok()?.into(),
                },
                None => return None,
            },
        };
        Some(if negative { number.negate() } else { number })
    }

    #[must_use]
    pub(crate) const fn width(self) -> FloatWidth {
        match self {
            Self::Float(_) => FloatWidth::F32,
            Self::Double(_) => FloatWidth::F64,
        }
    }

    /// The same number as a binary64 number.
    pub(crate) fn to_f64(self) -> f64 {
        match self {
            Self::Float(x) => f64::from(x.get()),
            Self::Double(x) => x.get(),
        }
    }

    /// The number of the type `width` that is the nearest to this one.
    pub(crate) fn convert(self, width: FloatWidth) -> Self {
        // A binary32 number is also a binary64 number, so this rounds at most once.
        Self::exact(width, self.to_f64())
    }

    /// The result of an operator that rounds once. `None` for another operator, and for
    /// numbers of two types.
    pub(crate) fn arithmetic(op: BinOp, lhs: Self, rhs: Self) -> Option<Self> {
        macro_rules! apply {
            ($a:expr, $b:expr) => {{
                let (a, b) = ($a.get(), $b.get());
                Some(
                    match op {
                        BinOp::Add => a + b,
                        BinOp::Sub => a - b,
                        BinOp::Mul => a * b,
                        BinOp::Div => a / b,
                        _ => return None,
                    }
                    .into(),
                )
            }};
        }
        match (lhs, rhs) {
            (Self::Float(a), Self::Float(b)) => apply!(a, b),
            (Self::Double(a), Self::Double(b)) => apply!(a, b),
            _ => None,
        }
    }

    /// The result of `compare`, which is `Greater` when one of the numbers is NaN.
    pub(crate) fn compare(self, other: Self) -> Ordering {
        self.to_f64()
            .partial_cmp(&other.to_f64())
            .unwrap_or(Ordering::Greater)
    }

    /// Whether no operator but `/=` holds for the two numbers, since one is NaN.
    pub(crate) fn is_unordered(self, other: Self) -> bool {
        self.to_f64().is_nan() || other.to_f64().is_nan()
    }

    pub(crate) fn negate(self) -> Self {
        Self::exact(self.width(), -self.to_f64())
    }

    pub(crate) fn abs(self) -> Self {
        Self::exact(self.width(), self.to_f64().abs())
    }

    /// The sign as a number. Zero and NaN are their own signs.
    pub(crate) fn signum(self) -> Self {
        let x = self.to_f64();
        if x == 0.0 || x.is_nan() {
            return self;
        }
        Self::exact(self.width(), x.signum())
    }

    pub(crate) fn recip(self) -> Self {
        match self {
            Self::Float(x) => (1.0 / x.get()).into(),
            Self::Double(x) => (1.0 / x.get()).into(),
        }
    }

    pub(crate) fn sqrt(self) -> Self {
        match self {
            Self::Float(x) => x.get().sqrt().into(),
            Self::Double(x) => x.get().sqrt().into(),
        }
    }
}

/// How a number is made an integer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rounding {
    Truncate,
    /// To the nearest integer, and to the even one of two.
    Nearest,
    Ceiling,
    Floor,
}

impl Floating {
    /// The integers `m` and `e` of the number `m * 2^e`. The bits of `m` are those of a
    /// significand, except for `(0, 0)`. An infinity and NaN give the numbers above the finite
    /// ones that GHC has for them.
    fn decode(self) -> (BigInt, i64) {
        let width = self.width();
        let x = self.to_f64();
        let top = 1 << (width.precision() - 1);
        // `2^e` for `top * 2^e`, the power of two above the finite numbers.
        let above = width.max_exponent() - width.precision() as i64 + 1;
        let (mut m, mut e) = if x.is_nan() {
            (top + top / 2, above)
        } else if x.is_infinite() {
            (top, above)
        } else if x == 0.0 {
            return (BigInt::zero(), 0);
        } else {
            significand(width, x.abs())
        };
        while m < top {
            m *= 2;
            e -= 1;
        }
        let m = BigInt::from_nat(BigNat::from_u64(m));
        (if x < 0.0 { m.negate() } else { m }, e)
    }

    /// The number `m * 2^e`, rounded once.
    fn encode(
        width: FloatWidth,
        m: &BigInt,
        e: &BigInt,
        meter: &mut impl WorkMeter,
    ) -> Result<Self, NumericError> {
        let zero = || Self::exact(width, if m.is_neg() { -0.0 } else { 0.0 });
        let bits = i64::try_from(m.magnitude().bit_len()).expect("a number fits in memory");
        // Exponents outside of this range give an infinity or a zero.
        let range = 2 * FloatWidth::F64.max_exponent() + bits;
        let size = e.magnitude().to_u64().and_then(|n| i64::try_from(n).ok());
        let size = size.map_or(range, |n| n.min(range));
        let e = if e.is_neg() { -size } else { size };
        if m.is_zero() || bits + e < width.min_exponent() {
            return Ok(zero());
        }
        if bits + e > width.max_exponent() {
            let infinity = Self::exact(width, f64::INFINITY);
            return Ok(if m.is_neg() {
                infinity.negate()
            } else {
                infinity
            });
        }
        let power = BigNat::one().shl(e.unsigned_abs())?;
        let rounded = if e < 0 {
            round(width, m, &power, meter)?
        } else {
            let magnitude = BigInt::from_nat(m.magnitude().shl(e.unsigned_abs())?);
            let n = if m.is_neg() {
                magnitude.negate()
            } else {
                magnitude
            };
            round(width, &n, &BigNat::one(), meter)?
        };
        Ok(Self::exact(width, rounded))
    }

    /// The exact number. An infinity and NaN give the integers of [`Self::decode`].
    pub(crate) fn to_rat(self, meter: &mut impl WorkMeter) -> Result<BigRat, NumericError> {
        let (m, e) = self.decode();
        let power = BigNat::one().shl(e.unsigned_abs())?;
        if e < 0 {
            return BigRat::new(m, power, meter);
        }
        let n = m.checked_mul(&BigInt::from_nat(power), meter)?;
        Ok(BigRat::from_int(n))
    }

    /// The integer that `rounding` makes of the number.
    fn to_integer(
        self,
        rounding: Rounding,
        meter: &mut impl WorkMeter,
    ) -> Result<BigInt, NumericError> {
        let x = self.to_f64();
        let whole = match rounding {
            Rounding::Truncate => x.trunc(),
            Rounding::Nearest => x.round_ties_even(),
            Rounding::Ceiling => x.ceil(),
            Rounding::Floor => x.floor(),
        };
        // An integer between two numbers of a type is one too.
        let rat = Self::exact(self.width(), whole).to_rat(meter)?;
        Ok(rat.numerator().clone())
    }

    /// What `truncate` leaves of the number.
    fn fraction(self) -> Self {
        let x = self.to_f64();
        let rest = x - x.trunc();
        let is_none = rest == 0.0 || !rest.is_finite();
        Self::exact(self.width(), if is_none { 0.0 } else { rest })
    }

    /// The numbers from `first` in steps of `step` up to `last`, or down to it when `is_up` is
    /// false. `None` when the list has no end.
    fn range(
        first: Self,
        step: Self,
        last: Self,
        is_up: bool,
        meter: &mut impl WorkMeter,
    ) -> Option<Result<Vec<Self>, NumericError>> {
        let width = first.width();
        let one = Self::exact(width, 1.0);
        let calculate = |op, a, b| Self::arithmetic(op, a, b).expect("numbers of one type");
        let element = |k| calculate(BinOp::Add, first, calculate(BinOp::Mul, k, step));
        let is_inside = |x: Self| {
            let (x, last) = (x.to_f64(), last.to_f64());
            if is_up { x <= last } else { x >= last }
        };
        let mut k = Self::exact(width, 0.0);
        let mut next = element(k);
        // The count does not grow above this number.
        let top = Self::exact(width, power_of_two(width.precision() as i64));
        if is_inside(next) && is_inside(element(top)) {
            return None;
        }
        let mut out = Vec::new();
        while is_inside(next) {
            if let Err(err) = meter.charge(1) {
                return Some(Err(err));
            }
            out.push(next);
            k = calculate(BinOp::Add, k, one);
            next = element(k);
        }
        Some(Ok(out))
    }

    /// The list of `enumFromTo`, or of `enumFromThenTo` with the second element `then`.
    fn enumerate(
        first: Self,
        then: Option<Self>,
        last: Self,
        meter: &mut impl WorkMeter,
    ) -> Option<Result<Vec<Self>, NumericError>> {
        let width = first.width();
        let half = Self::exact(width, 0.5);
        let step = match then {
            Some(then) => Self::arithmetic(BinOp::Sub, then, first)?,
            None => Self::exact(width, 1.0),
        };
        let is_up = then.is_none_or(|then| then.to_f64() >= first.to_f64());
        let margin = Self::arithmetic(BinOp::Mul, step, half)?;
        let last = Self::arithmetic(BinOp::Add, last, margin)?;
        Self::range(first, step, last, is_up, meter)
    }
}

impl From<f32> for Floating {
    fn from(x: f32) -> Self {
        Self::Float(FloatBits::new(x))
    }
}

impl From<f64> for Floating {
    fn from(x: f64) -> Self {
        Self::Double(DoubleBits::new(x))
    }
}

impl From<Floating> for crate::eval::Value {
    fn from(x: Floating) -> Self {
        match x {
            Floating::Float(x) => Self::Float(x),
            Floating::Double(x) => Self::Double(x),
        }
    }
}

/// The text of `show`.
impl std::fmt::Display for Floating {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let x = self.to_f64();
        if x.is_nan() {
            return f.write_str("NaN");
        }
        if x.is_sign_negative() {
            f.write_str("-")?;
        }
        if x.is_infinite() {
            return f.write_str("Infinity");
        }
        if x == 0.0 {
            return f.write_str("0.0");
        }
        let (digits, exponent) = shortest_digits(self.width(), x.abs());
        // The digits after the point, of which there is at least one.
        let fraction = |digits: &str| match digits {
            "" => "0".to_owned(),
            digits => digits.to_owned(),
        };
        match usize::try_from(exponent) {
            Ok(last) if last < 7 => {
                let digits = format!("{digits:0<width$}", width = last + 1);
                let (whole, rest) = digits.split_at(last + 1);
                write!(f, "{whole}.{}", fraction(rest))
            }
            Err(_) if exponent == -1 => write!(f, "0.{digits}"),
            _ => {
                let (whole, rest) = digits.split_at(1);
                write!(f, "{whole}.{}e{exponent}", fraction(rest))
            }
        }
    }
}

/// `2^exponent`, which is a binary64 number.
fn power_of_two(exponent: i64) -> f64 {
    let bits = if exponent >= -1022 {
        (exponent + 1023) << 52
    } else {
        1 << (exponent + 1074)
    };
    f64::from_bits(bits as u64)
}

/// The number of the type `width` that is the nearest to `num / den`, or the one with an even
/// significand when two are.
fn round(
    width: FloatWidth,
    num: &BigInt,
    den: &BigNat,
    meter: &mut impl WorkMeter,
) -> Result<f64, NumericError> {
    let magnitude = num.magnitude();
    if magnitude.is_zero() {
        return Ok(0.0);
    }
    let signed = |x: f64| if num.is_neg() { -x } else { x };
    let bits = |n: &BigNat| i64::try_from(n.bit_len()).expect("a number fits in memory");
    // The quotient is between `2^(scale - 1)` and `2^(scale + 1)`.
    let scale = bits(magnitude) - bits(den);
    if scale > width.max_exponent() {
        return Ok(signed(f64::INFINITY));
    }
    if scale + 1 < width.min_exponent() {
        return Ok(signed(0.0));
    }
    let precision = width.precision();
    // The exponent of the last bit of the result. The quotient has `precision` bits or one
    // more, and the second try removes that one.
    let mut last = (scale - precision as i64).max(width.min_exponent());
    let (quotient, rem, divisor) = loop {
        let shift = last.unsigned_abs();
        let (dividend, divisor) = if last < 0 {
            (magnitude.shl(shift)?, den.clone())
        } else {
            (magnitude.clone(), den.shl(shift)?)
        };
        let (quotient, rem) = dividend.div_rem(&divisor, meter)?;
        if quotient.bit_len() <= precision {
            break (quotient, rem, divisor);
        }
        last += 1;
    };
    let quotient = quotient
        .to_u64()
        .expect("a significand has at most 53 bits");
    let rounds_up = match rem.shl(1)?.cmp(&divisor) {
        Ordering::Less => false,
        Ordering::Equal => quotient % 2 == 1,
        Ordering::Greater => true,
    };
    let quotient = quotient + u64::from(rounds_up);
    let top = last + i64::from(64 - quotient.leading_zeros());
    let result = if top > width.max_exponent() {
        f64::INFINITY
    } else {
        quotient as f64 * power_of_two(last)
    };
    Ok(signed(result))
}

/// The integer `m` and the exponent `e` with `x = m * 2^e`, for a positive finite number. `m`
/// has all the bits of a significand unless `x` is subnormal.
fn significand(width: FloatWidth, x: f64) -> (u64, i64) {
    let (bits, stored) = match width {
        FloatWidth::F32 => (u64::from((x as f32).to_bits()), 23),
        FloatWidth::F64 => (x.to_bits(), 52),
    };
    let fraction = bits & ((1 << stored) - 1);
    match bits >> stored {
        0 => (fraction, width.min_exponent()),
        biased => (
            fraction | 1 << stored,
            width.min_exponent() + biased as i64 - 1,
        ),
    }
}

/// The shortest decimal digits that are nearer to the positive number `x` than to another
/// number of its type, with the exponent of the first digit. A decimal number halfway to a
/// neighbor is not used, as in GHC.
fn shortest_digits(width: FloatWidth, x: f64) -> (String, i64) {
    let (m, e) = significand(width, x);
    // The number and the points halfway to its neighbors, in quarters of the last bit.
    let is_smallest_of_exponent = m == 1 << (width.precision() - 1) && e > width.min_exponent();
    let unit = power((e - 2).max(0) as u64, 2);
    let den = power((2 - e).max(0) as u64, 2);
    let quarters = |n: u64| product(&BigNat::from_u64(n), &unit);
    let value = quarters(4 * m);
    let low = quarters(4 * m - if is_smallest_of_exponent { 1 } else { 2 });
    let high = quarters(4 * m + 2);

    // Digits of the standard library may be a point halfway to a neighbor, so they are never
    // longer than the result.
    let start = match width {
        FloatWidth::F32 => format!("{:e}", x as f32),
        FloatWidth::F64 => format!("{x:e}"),
    };
    let (start, exponent) = start.split_once('e').expect("a number in the form `1.5e3`");
    let mut exponent: i64 = exponent.parse().expect("a decimal exponent");
    let mut count = start.bytes().filter(u8::is_ascii_digit).count() as i64;
    // `value * ten.0 / (den * ten.1)` has the digits up to the last one before its point.
    let scaled = |last: i64| {
        let ten = power(last.unsigned_abs(), 10);
        if last < 0 {
            (ten, den.clone())
        } else {
            (BigNat::one(), product(&den, &ten))
        }
    };
    let (up, down) = scaled(exponent);
    if product(&value, &up) < down {
        exponent -= 1;
    }
    loop {
        let last = exponent - count + 1;
        let (up, down) = scaled(last);
        let (below, rem) = product(&value, &up)
            .div_rem(&down, &mut Unmetered)
            .expect("a denominator is not 0");
        let above = sum(&below, &BigNat::one());
        let fits_below = product(&below, &down) > product(&low, &up);
        let fits_above = !rem.is_zero() && product(&above, &down) < product(&high, &up);
        let nearest = if fits_above && (!fits_below || sum(&rem, &rem) >= down) {
            Some(above)
        } else {
            fits_below.then_some(below)
        };
        if let Some(digits) = nearest {
            let digits = digits.to_string();
            let first = last + digits.len() as i64 - 1;
            return (digits.trim_end_matches('0').to_owned(), first);
        }
        count += 1;
    }
}

/// The product of numbers with a few thousand bits, which is always within the limits.
fn product(a: &BigNat, b: &BigNat) -> BigNat {
    a.checked_mul(b, &mut Unmetered).expect("a small product")
}

/// The sum of numbers with a few thousand bits.
fn sum(a: &BigNat, b: &BigNat) -> BigNat {
    a.checked_add(b, &mut Unmetered).expect("a small sum")
}

/// `base^exponent`, for the exponents of floating-point numbers.
fn power(exponent: u64, base: u64) -> BigNat {
    BigNat::from_u64(base)
        .checked_pow(&BigNat::from_u64(exponent), &mut Unmetered)
        .expect("a small power")
}

/// The integer with a prefix such as `0x`. `None` without a prefix, and `Some(None)` when the
/// digits after it are wrong. An integer above the finite numbers can be a smaller one that
/// is also above them.
fn integer_with_base(text: &str) -> Option<Option<BigNat>> {
    let (prefix, digits) = text.split_at_checked(2)?;
    let bits: u32 = match prefix {
        "0x" | "0X" => 4,
        "0o" | "0O" => 3,
        "0b" | "0B" => 1,
        _ => return None,
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(1 << bits)) {
        return Some(None);
    }
    let base = BigNat::from_u64(1 << bits);
    let mut n = BigNat::zero();
    for digit in digits.chars().filter_map(|c| c.to_digit(1 << bits)) {
        if n.bit_len() > FloatWidth::F64.max_exponent().unsigned_abs() {
            break;
        }
        n = sum(&product(&n, &base), &BigNat::from_u64(u64::from(digit)));
    }
    Some(Some(n))
}

/// Whether `text` is a decimal number with digits on both sides of a point.
fn is_decimal(text: &str) -> bool {
    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (number, exponent) = match text.split_once(['e', 'E']) {
        Some((number, exponent)) => (number, Some(exponent)),
        None => (text, None),
    };
    let has_exponent = exponent.is_none_or(|e| is_digits(e.strip_prefix(['+', '-']).unwrap_or(e)));
    let has_number = match number.split_once('.') {
        Some((whole, fraction)) => is_digits(whole) && is_digits(fraction),
        None => is_digits(number),
    };
    has_number && has_exponent
}

/// Whether `expr` is made of numeric literals and arithmetic operators only.
pub(crate) fn is_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Nat(_) | Expr::Rat(_) => true,
        Expr::Neg(inner) => is_literal(&inner.node),
        Expr::BinOp {
            op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow,
            lhs,
            rhs,
        } => is_literal(&lhs.node) && is_literal(&rhs.node),
        _ => false,
    }
}

/// Whether `expr` has a numeric literal that can take its type from the place of `expr`, or may
/// have one in an argument.
pub(crate) fn has_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Nat(_) | Expr::Rat(_) | Expr::App(..) => true,
        Expr::Neg(inner) => has_literal(&inner.node),
        Expr::BinOp { lhs, rhs, .. } => has_literal(&lhs.node) || has_literal(&rhs.node),
        Expr::List(parts) | Expr::Tuple(parts) => parts.iter().any(|part| has_literal(&part.node)),
        _ => false,
    }
}

/// Whether the literal `expr` has a point or an exponent in it.
pub(crate) fn has_fraction(expr: &Expr) -> bool {
    match expr {
        Expr::Rat(_) => true,
        Expr::Neg(inner) => has_fraction(&inner.node),
        Expr::BinOp { lhs, rhs, .. } => has_fraction(&lhs.node) || has_fraction(&rhs.node),
        _ => false,
    }
}

/// The exact value of `expr`, for which [`is_literal`] holds.
fn exact(expr: &Expr, meter: &mut impl WorkMeter) -> Result<NumericValue, NumericError> {
    let invalid = |message: &str| NumericError::InvalidLiteral(message.to_owned());
    match expr {
        Expr::Nat(n) => Ok(NumericValue::Nat(n.clone())),
        Expr::Rat(r) => Ok(NumericValue::Rat(r.clone())),
        Expr::Neg(inner) => Ok(match exact(&inner.node, meter)? {
            NumericValue::Nat(n) => NumericValue::Int(BigInt::from_nat(n).negate()),
            NumericValue::Int(n) => NumericValue::Int(n.negate()),
            NumericValue::Rat(r) => NumericValue::Rat(r.negate()),
        }),
        Expr::BinOp { op, lhs, rhs } => {
            let (lhs, rhs) = (exact(&lhs.node, meter)?, exact(&rhs.node, meter)?);
            match op {
                BinOp::Add => lhs.checked_add(&rhs, meter),
                BinOp::Sub => lhs.checked_sub(&rhs, meter),
                BinOp::Mul => lhs.checked_mul(&rhs, meter),
                BinOp::Div => lhs.checked_div(&rhs, meter),
                BinOp::Pow => lhs.checked_pow(&rhs, meter),
                _ => Err(invalid("not an arithmetic operator")),
            }
        }
        _ => Err(invalid("not a numeric literal")),
    }
}

/// The value of `expr`, which the type checker recorded as a literal of the type `width`: a
/// numeric literal, or a conversion of one.
pub(crate) fn literal(width: FloatWidth, expr: &Expr) -> Result<Floating, NumericError> {
    let number = match expr {
        Expr::App(_, arg) => &arg.node,
        expr => expr,
    };
    let mut meter = StepLimit::new(LITERAL_STEPS);
    let value = exact(number, &mut meter)?;
    Floating::from_rat(width, &value.widen_to_rat(), &mut meter)
}

/// The value of the pattern `number` of the type `width`.
pub(crate) fn pattern(width: FloatWidth, number: &BigRat) -> Result<Floating, NumericError> {
    Floating::from_rat(width, number, &mut StepLimit::new(LITERAL_STEPS))
}

/// A function of `std::Float` or `std::Double`, or a method of a class at one of the types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloatOp {
    Nan,
    Infinity,
    /// The nearest number to a number of any type.
    Convert,
    IsNan,
    IsInfinite,
    IsNegativeZero,
    Sqrt,
    Abs,
    Negate,
    Signum,
    Subtract,
    Recip,
    Read,
    ToRational,
    ToInteger(Rounding),
    ProperFraction,
    Succ,
    Pred,
    EnumFromTo,
    EnumFromThenTo,
    Decode,
    Encode,
}

/// An argument of a [`FloatOp`].
pub(crate) enum FloatArg<'a> {
    Exact(NumericValue),
    Floating(Floating),
    Text(&'a str),
}

/// The result of a [`FloatOp`].
pub(crate) enum FloatResult {
    Floating(Floating),
    Bool(bool),
    /// `Nothing` for a text that is no number.
    Read(Option<Floating>),
    Rat(BigRat),
    Integer(BigInt),
    /// The integer and the rest that `properFraction` returns.
    Split(BigInt, Floating),
    List(Vec<Floating>),
    /// The significand and the exponent.
    Decoded(BigInt, i64),
}

/// Why a [`FloatOp`] has no value.
#[derive(Debug)]
pub(crate) enum FloatError {
    Number(NumericError),
    /// A list has no end, because the next number is the same one or no bound stops it.
    Endless,
}

impl From<NumericError> for FloatError {
    fn from(err: NumericError) -> Self {
        Self::Number(err)
    }
}

/// The message for a list that has no end.
pub(crate) const ENDLESS: &str =
    "the list of floating-point numbers has no end, so it exceeds the evaluation step limit";

/// The type and the operation of the function `name`: a canonical name of the standard
/// library, or a name that [`method_name`] made.
pub(crate) fn function(name: &str) -> Option<(FloatWidth, FloatOp)> {
    if let Some((method, ty)) = name.split_once("::") {
        return Some((FloatWidth::from_name(ty)?, method_op(method)?));
    }
    let (ty, function) = name.split_once('.')?;
    let width = FloatWidth::from_name(ty)?;
    let op = match function {
        "nan" => FloatOp::Nan,
        "infinity" => FloatOp::Infinity,
        "fromIntegral" | "fromRational" | "float2Double" | "double2Float" => FloatOp::Convert,
        "isNaN" => FloatOp::IsNan,
        "isInfinite" => FloatOp::IsInfinite,
        "isNegativeZero" => FloatOp::IsNegativeZero,
        "sqrt" => FloatOp::Sqrt,
        "__decode" => FloatOp::Decode,
        "__encode" => FloatOp::Encode,
        _ => return None,
    };
    Some((width, op))
}

/// The number of arguments of the function `name` of `std::Float` or `std::Double`. `None` for
/// a name without a definition here.
#[must_use]
pub fn arity(name: &str) -> Option<usize> {
    function(name).map(|(_, op)| op.arity())
}

fn method_op(method: &str) -> Option<FloatOp> {
    Some(match method {
        "Num.abs" => FloatOp::Abs,
        "Num.negate" => FloatOp::Negate,
        "Num.signum" => FloatOp::Signum,
        "Num.subtract" => FloatOp::Subtract,
        "Fractional.recip" => FloatOp::Recip,
        "Fractional.fromRational" | "Fractional.realToFrac" | "Enum.toEnum" => FloatOp::Convert,
        "Real.toRational" => FloatOp::ToRational,
        "RealFrac.truncate" | "Enum.fromEnum" => FloatOp::ToInteger(Rounding::Truncate),
        "RealFrac.round" => FloatOp::ToInteger(Rounding::Nearest),
        "RealFrac.ceiling" => FloatOp::ToInteger(Rounding::Ceiling),
        "RealFrac.floor" => FloatOp::ToInteger(Rounding::Floor),
        "RealFrac.properFraction" => FloatOp::ProperFraction,
        "Enum.succ" => FloatOp::Succ,
        "Enum.pred" => FloatOp::Pred,
        "Enum.enumFromTo" => FloatOp::EnumFromTo,
        "Enum.enumFromThenTo" => FloatOp::EnumFromThenTo,
        "Read.read" => FloatOp::Read,
        _ => return None,
    })
}

/// The name of the function for the method `method` at the type `width`. `None` for a name
/// that is not such a method.
pub(crate) fn method_name(method: &str, width: FloatWidth) -> Option<String> {
    method_op(method).map(|_| format!("{method}::{width}"))
}

impl FloatOp {
    pub(crate) const fn arity(self) -> usize {
        match self {
            Self::Nan | Self::Infinity => 0,
            Self::Subtract | Self::EnumFromTo | Self::Encode => 2,
            Self::EnumFromThenTo => 3,
            _ => 1,
        }
    }

    /// The value for `args`. `None` when an argument has another type.
    pub(crate) fn apply(
        self,
        width: FloatWidth,
        args: &[FloatArg<'_>],
        meter: &mut impl WorkMeter,
    ) -> Result<Option<FloatResult>, FloatError> {
        Ok(Some(match (self, args) {
            (Self::Convert, [FloatArg::Exact(n)]) => {
                FloatResult::Floating(Floating::from_rat(width, &n.widen_to_rat(), meter)?)
            }
            (Self::Encode, [FloatArg::Exact(m), FloatArg::Exact(e)]) => {
                let (Some(m), Some(e)) = (m.widen_to_int(), e.widen_to_int()) else {
                    return Ok(None);
                };
                FloatResult::Floating(Floating::encode(width, &m, &e, meter)?)
            }
            (Self::ToRational, [FloatArg::Floating(x)]) => FloatResult::Rat(x.to_rat(meter)?),
            (Self::ToInteger(rounding), [FloatArg::Floating(x)]) => {
                FloatResult::Integer(x.to_integer(rounding, meter)?)
            }
            (Self::ProperFraction, [FloatArg::Floating(x)]) => {
                let whole = x.to_integer(Rounding::Truncate, meter)?;
                FloatResult::Split(whole, x.fraction())
            }
            (Self::EnumFromTo, [FloatArg::Floating(first), FloatArg::Floating(last)]) => {
                let list = Floating::enumerate(*first, None, *last, meter);
                FloatResult::List(list.ok_or(FloatError::Endless)??)
            }
            (
                Self::EnumFromThenTo,
                [
                    FloatArg::Floating(first),
                    FloatArg::Floating(then),
                    FloatArg::Floating(last),
                ],
            ) => {
                let list = Floating::enumerate(*first, Some(*then), *last, meter);
                FloatResult::List(list.ok_or(FloatError::Endless)??)
            }
            _ => return Ok(self.calculate(width, args)),
        }))
    }

    /// The value for `args`, none of which is an exact number.
    fn calculate(self, width: FloatWidth, args: &[FloatArg<'_>]) -> Option<FloatResult> {
        let number = |x| Some(FloatResult::Floating(x));
        match (self, args) {
            (Self::Nan, []) => number(Floating::exact(width, f64::NAN)),
            (Self::Infinity, []) => number(Floating::exact(width, f64::INFINITY)),
            (Self::Convert, [FloatArg::Floating(x)]) => number(x.convert(width)),
            (Self::Read, [FloatArg::Text(text)]) => {
                Some(FloatResult::Read(Floating::read(width, text)))
            }
            (Self::Subtract, [FloatArg::Floating(a), FloatArg::Floating(b)]) => {
                number(Floating::arithmetic(BinOp::Sub, *b, *a)?)
            }
            (_, [FloatArg::Floating(x)]) => match self {
                Self::IsNan => Some(FloatResult::Bool(x.to_f64().is_nan())),
                Self::IsInfinite => Some(FloatResult::Bool(x.to_f64().is_infinite())),
                Self::IsNegativeZero => {
                    let x = x.to_f64();
                    Some(FloatResult::Bool(x == 0.0 && x.is_sign_negative()))
                }
                Self::Sqrt => number(x.sqrt()),
                Self::Abs => number(x.abs()),
                Self::Negate => number(x.negate()),
                Self::Signum => number(x.signum()),
                Self::Recip => number(x.recip()),
                Self::Succ | Self::Pred => {
                    let op = if self == Self::Succ {
                        BinOp::Add
                    } else {
                        BinOp::Sub
                    };
                    number(Floating::arithmetic(op, *x, Floating::exact(width, 1.0))?)
                }
                Self::Decode => {
                    let (m, e) = x.decode();
                    Some(FloatResult::Decoded(m, e))
                }
                _ => None,
            },
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
