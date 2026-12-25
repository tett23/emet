//! The functions of `std::Ratio`, `Int.toRat`, and `String.fromRat`, which the evaluator and
//! the mSSA VM share (Emet ADR 0157).

use std::fmt;

use crate::numeric::{BigInt, BigRat, NumericError, RoundedDecimal, WorkMeter};

/// A function on rational numbers. The four functions with a body in `stdlib/Ratio.emet` are
/// not among them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RatFunction {
    Make,
    /// `Ratio.fromInt` and `Int.toRat`.
    FromInt,
    Numerator,
    Denominator,
    Recip,
    ProperFraction,
    Round(RatRounding),
    ToText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RatRounding {
    Floor,
    Ceiling,
    Truncate,
    /// Halves go away from `0`.
    Nearest,
}

pub(crate) enum RatResult {
    Rat(BigRat),
    Int(BigInt),
    Maybe(Option<BigRat>),
    Split(BigInt, BigRat),
    Text(String),
}

#[derive(Debug)]
pub(crate) enum RatError {
    Number(NumericError),
    /// `String.fromRat` needs too many digits. The text describes the digits.
    TooLong(String),
}

/// The most digits after the decimal point in a result of `String.fromRat`.
const MAX_FRAC_DIGITS: u64 = 1000;

impl RatError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Number(err) => err.code(),
            Self::TooLong(_) => "E04108",
        }
    }
}

impl fmt::Display for RatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(err) => err.fmt(f),
            Self::TooLong(places) => write!(
                f,
                "String.fromRat {places} exceed {MAX_FRAC_DIGITS}-digit limit"
            ),
        }
    }
}

impl From<NumericError> for RatError {
    fn from(err: NumericError) -> Self {
        Self::Number(err)
    }
}

impl RatFunction {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "Ratio.make" => Self::Make,
            "Ratio.fromInt" | "Int.toRat" => Self::FromInt,
            "Ratio.numerator" => Self::Numerator,
            "Ratio.denominator" => Self::Denominator,
            "Ratio.recip" => Self::Recip,
            "Ratio.properFraction" => Self::ProperFraction,
            "Ratio.floor" => Self::Round(RatRounding::Floor),
            "Ratio.ceiling" => Self::Round(RatRounding::Ceiling),
            "Ratio.truncate" => Self::Round(RatRounding::Truncate),
            "Ratio.round" => Self::Round(RatRounding::Nearest),
            "String.fromRat" => Self::ToText,
            _ => return None,
        })
    }

    pub(crate) fn arity(self) -> usize {
        if self == Self::Make { 2 } else { 1 }
    }

    /// The result for `args`. `None` when their number is not [`Self::arity`].
    pub(crate) fn apply(
        self,
        args: &[BigRat],
        meter: &mut impl WorkMeter,
    ) -> Option<Result<RatResult, RatError>> {
        match (self, args) {
            (Self::Make, [num, den]) => Some(if den.is_zero() {
                Ok(RatResult::Maybe(None))
            } else {
                num.checked_div(den, meter)
                    .map(|x| RatResult::Maybe(Some(x)))
                    .map_err(RatError::from)
            }),
            (_, [x]) if self != Self::Make => Some(self.apply_one(x, meter)),
            _ => None,
        }
    }

    fn apply_one(self, x: &BigRat, meter: &mut impl WorkMeter) -> Result<RatResult, RatError> {
        Ok(match self {
            Self::Make | Self::FromInt => RatResult::Rat(x.clone()),
            Self::Numerator => RatResult::Int(x.numerator().clone()),
            Self::Denominator => RatResult::Int(BigInt::from_nat(x.denominator().clone())),
            Self::Recip => RatResult::Rat(BigRat::one().checked_div(x, meter)?),
            Self::ProperFraction => {
                let (quot, rem) = truncated(x, meter)?;
                RatResult::Split(quot, BigRat::new(rem, x.denominator().clone(), meter)?)
            }
            Self::Round(rounding) => RatResult::Int(rounded(x, rounding, meter)?),
            Self::ToText => RatResult::Text(to_text(x, meter)?),
        })
    }
}

/// The integer part of `x` and the numerator of the rest, which has the sign of `x`.
fn truncated(x: &BigRat, meter: &mut impl WorkMeter) -> Result<(BigInt, BigInt), NumericError> {
    let den = BigInt::from_nat(x.denominator().clone());
    x.numerator().div_rem_trunc(&den, meter)
}

fn rounded(
    x: &BigRat,
    rounding: RatRounding,
    meter: &mut impl WorkMeter,
) -> Result<BigInt, NumericError> {
    let (quot, rem) = truncated(x, meter)?;
    let is_neg = x.numerator().is_neg();
    let moves = match rounding {
        RatRounding::Floor => is_neg && !rem.is_zero(),
        RatRounding::Ceiling => !is_neg && !rem.is_zero(),
        RatRounding::Truncate => false,
        RatRounding::Nearest => {
            let twice = rem.checked_mul(&BigInt::from_i64(2), meter)?;
            twice.abs() >= *x.denominator()
        }
    };
    match (moves, is_neg) {
        (false, _) => Ok(quot),
        (true, true) => quot.checked_sub(&BigInt::one(), meter),
        (true, false) => quot.checked_add(&BigInt::one(), meter),
    }
}

/// The decimal form of `x`, with 17 digits when no finite one exists.
fn to_text(x: &BigRat, meter: &mut impl WorkMeter) -> Result<String, RatError> {
    if let Some(n) = x.to_integer() {
        return Ok(n.to_decimal(meter)?);
    }
    let (digits, places) = match x.rounded_decimal(MAX_FRAC_DIGITS, meter)? {
        RoundedDecimal::Digits { digits, places } => (digits, places as usize),
        RoundedDecimal::TooLong { places } => {
            return Err(RatError::TooLong(places.map_or_else(
                || "rounded decimal places".to_owned(),
                |places| format!("decimal places ({places})"),
            )));
        }
    };
    let sign = if x.numerator().is_neg() { "-" } else { "" };
    // One digit stays before the point.
    let padded = format!("{digits:0>width$}", width = places + 1);
    let (whole, frac) = padded.split_at(padded.len() - places);
    let frac = frac.trim_end_matches('0');
    let point = if frac.is_empty() { "" } else { "." };
    Ok(format!("{sign}{whole}{point}{frac}"))
}
