//! Calculations on little-endian sequences of 64-bit words, which end with a word that is
//! not `0`. Every allocation can fail with [`NumericError::OutOfMemory`].

use std::cmp::Ordering;

use super::NumericError;

type Words = Result<Vec<u64>, NumericError>;

/// The length of the shorter factor from which a product uses Karatsuba's method.
pub(super) const KARATSUBA_WORDS: usize = 40;
/// The length of the divisor from which a division uses the method of Burnikel and Ziegler.
pub(super) const RECURSIVE_DIVISION_WORDS: usize = 64;
/// The length from which decimal text is made and read in halves.
pub(super) const RECURSIVE_DECIMAL_WORDS: usize = 32;

const DIGITS_PER_CHUNK: usize = 19;
/// `10^19`, the largest power of ten in a word.
const CHUNK: u64 = 10_000_000_000_000_000_000;

pub(super) fn trim(words: &mut Vec<u64>) {
    while words.last() == Some(&0) {
        words.pop();
    }
}

fn trimmed(mut words: &[u64]) -> &[u64] {
    while let [rest @ .., 0] = words {
        words = rest;
    }
    words
}

/// An empty vector with space for `len` words.
fn with_capacity(len: usize) -> Words {
    let mut words = Vec::new();
    words
        .try_reserve_exact(len)
        .map_err(|_| NumericError::OutOfMemory)?;
    Ok(words)
}

fn zeros(len: usize) -> Words {
    let mut words = with_capacity(len)?;
    words.resize(len, 0);
    Ok(words)
}

pub(super) fn copy(words: &[u64]) -> Words {
    let mut out = with_capacity(words.len())?;
    out.extend_from_slice(words);
    Ok(out)
}

pub(super) fn cmp(a: &[u64], b: &[u64]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

/// Adds `b` to `a`, and returns the carry. `a` is not shorter than `b`.
fn add_assign(a: &mut [u64], b: &[u64]) -> bool {
    let (low, high) = a.split_at_mut(b.len());
    let mut carry = false;
    for (a, &b) in low.iter_mut().zip(b) {
        let (sum, c1) = a.overflowing_add(b);
        let (sum, c2) = sum.overflowing_add(u64::from(carry));
        *a = sum;
        carry = c1 | c2;
    }
    for a in high {
        if !carry {
            break;
        }
        (*a, carry) = a.overflowing_add(1);
    }
    carry
}

/// Subtracts `b` from `a`, and returns the borrow. `a` is not shorter than `b`.
fn sub_assign(a: &mut [u64], b: &[u64]) -> bool {
    let (low, high) = a.split_at_mut(b.len());
    let mut borrow = false;
    for (a, &b) in low.iter_mut().zip(b) {
        let (diff, b1) = a.overflowing_sub(b);
        let (diff, b2) = diff.overflowing_sub(u64::from(borrow));
        *a = diff;
        borrow = b1 | b2;
    }
    for a in high {
        if !borrow {
            break;
        }
        (*a, borrow) = a.overflowing_sub(1);
    }
    borrow
}

pub(super) fn add(a: &[u64], b: &[u64]) -> Words {
    let (long, short) = if a.len() < b.len() { (b, a) } else { (a, b) };
    let mut out = with_capacity(long.len() + 1)?;
    out.extend_from_slice(long);
    if add_assign(&mut out, short) {
        out.push(1);
    }
    Ok(out)
}

/// `a - b`, for `a >= b`.
pub(super) fn sub(a: &[u64], b: &[u64]) -> Words {
    let mut out = copy(a)?;
    let borrow = sub_assign(&mut out, b);
    debug_assert!(!borrow);
    trim(&mut out);
    Ok(out)
}

/// `words << bits`.
pub(super) fn shl(words: &[u64], bits: u64) -> Words {
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let zeros = usize::try_from(bits / 64).map_err(|_| NumericError::OutOfMemory)?;
    let len = words.len().checked_add(zeros + 1);
    let mut out = with_capacity(len.ok_or(NumericError::OutOfMemory)?)?;
    out.resize(zeros, 0);
    let shift = (bits % 64) as u32;
    if shift == 0 {
        out.extend_from_slice(words);
        return Ok(out);
    }
    let mut carry = 0;
    for &w in words {
        out.push(w << shift | carry);
        carry = w >> (64 - shift);
    }
    if carry != 0 {
        out.push(carry);
    }
    Ok(out)
}

/// `words >> bits`.
pub(super) fn shr(words: &[u64], bits: u64) -> Words {
    let skipped = usize::try_from(bits / 64).unwrap_or(usize::MAX);
    let words = words.get(skipped..).unwrap_or_default();
    let mut out = copy(words)?;
    let shift = (bits % 64) as u32;
    if shift != 0 {
        let mut carry = 0;
        for w in out.iter_mut().rev() {
            (*w, carry) = (*w >> shift | carry, *w << (64 - shift));
        }
        trim(&mut out);
    }
    Ok(out)
}

/// The number of `0` bits below the lowest `1`, for a value that is not `0`.
pub(super) fn trailing_zeros(words: &[u64]) -> u64 {
    let zeros = words.iter().take_while(|&&w| w == 0).count();
    let bits = words.get(zeros).map_or(0, |w| w.trailing_zeros());
    zeros as u64 * 64 + u64::from(bits)
}

/// Adds `a * k` to `out`, and returns the carry. The two have the same length.
fn add_scaled(out: &mut [u64], a: &[u64], k: u64) -> u64 {
    let mut carry = 0;
    for (out, &a) in out.iter_mut().zip(a) {
        // The largest value is `(2^64 - 1)^2 + 2 (2^64 - 1) = 2^128 - 1`.
        let sum = u128::from(a) * u128::from(k) + u128::from(*out) + u128::from(carry);
        *out = sum as u64;
        carry = (sum >> 64) as u64;
    }
    carry
}

fn schoolbook(a: &[u64], b: &[u64]) -> Words {
    let mut out = zeros(a.len() + b.len())?;
    for (i, &k) in b.iter().enumerate() {
        out[i + a.len()] = add_scaled(&mut out[i..i + a.len()], a, k);
    }
    trim(&mut out);
    Ok(out)
}

pub(super) fn mul(a: &[u64], b: &[u64]) -> Words {
    let (long, short) = if a.len() < b.len() { (b, a) } else { (a, b) };
    if short.is_empty() {
        return Ok(Vec::new());
    }
    if short.len() < KARATSUBA_WORDS {
        return schoolbook(long, short);
    }
    let half = long.len().div_ceil(2);
    if short.len() <= half {
        // Each part of the long factor is as long as the short one.
        let mut out = zeros(long.len() + short.len())?;
        for (i, part) in long.chunks(short.len()).enumerate() {
            let product = mul(trimmed(part), short)?;
            add_assign(&mut out[i * short.len()..], &product);
        }
        trim(&mut out);
        return Ok(out);
    }
    let (a0, a1) = (trimmed(&long[..half]), &long[half..]);
    let (b0, b1) = (trimmed(&short[..half]), &short[half..]);
    let low = mul(a0, b0)?;
    let high = mul(a1, b1)?;
    let mut middle = mul(&add(a0, a1)?, &add(b0, b1)?)?;
    sub_assign(&mut middle, &low);
    sub_assign(&mut middle, &high);
    trim(&mut middle);
    let mut out = zeros(long.len() + short.len())?;
    out[..low.len()].copy_from_slice(&low);
    out[2 * half..][..high.len()].copy_from_slice(&high);
    add_assign(&mut out[half..], &middle);
    trim(&mut out);
    Ok(out)
}

/// Divides `high * 2^64 + low` by `divisor`, for `high < divisor`.
fn div_word(high: u64, low: u64, divisor: u64) -> (u64, u64) {
    let value = u128::from(high) << 64 | u128::from(low);
    let quot = (value / u128::from(divisor)) as u64;
    (quot, low.wrapping_sub(quot.wrapping_mul(divisor)))
}

/// Divides `words` by `divisor`, and returns the remainder.
fn div_assign_word(words: &mut Vec<u64>, divisor: u64) -> u64 {
    let mut rem = 0;
    for w in words.iter_mut().rev() {
        (*w, rem) = div_word(rem, *w, divisor);
    }
    trim(words);
    rem
}

/// The quotient and the remainder of `a / b`, for `b` that is not `0`.
pub(super) fn div_rem(a: &[u64], b: &[u64]) -> Result<(Vec<u64>, Vec<u64>), NumericError> {
    if cmp(a, b).is_lt() {
        return Ok((Vec::new(), copy(a)?));
    }
    if let [divisor] = *b {
        let mut quot = copy(a)?;
        let mut rem = with_capacity(1)?;
        rem.push(div_assign_word(&mut quot, divisor));
        trim(&mut rem);
        return Ok((quot, rem));
    }
    // The highest bit of the divisor becomes `1`.
    let shift = u64::from(b[b.len() - 1].leading_zeros());
    if b.len() < RECURSIVE_DIVISION_WORDS || a.len() - b.len() < RECURSIVE_DIVISION_WORDS {
        let (quot, rem) = long_division(shl(a, shift)?, &shl(b, shift)?)?;
        return Ok((quot, shr(&rem, shift)?));
    }
    // The length of the divisor becomes `small * 2^k`, so that it can be halved `k` times.
    let mut len = b.len();
    let mut halvings = 0;
    while len >= RECURSIVE_DIVISION_WORDS {
        len = len.div_ceil(2);
        halvings += 1;
    }
    let len = len << halvings;
    let shift = shift + (len - b.len()) as u64 * 64;
    let (a, b) = (shl(a, shift)?, shl(b, shift)?);
    let mut quot = zeros(a.len().next_multiple_of(len))?;
    let mut rem = Vec::new();
    for (i, part) in a.chunks(len).enumerate().rev() {
        let (q, r) = divide_two_by_one(&join(&rem, part, len)?, &b)?;
        quot[i * len..][..q.len()].copy_from_slice(&q);
        rem = r;
    }
    trim(&mut quot);
    Ok((quot, shr(&rem, shift)?))
}

/// `high * 2^(64 * len) + low`, for `low` that has at most `len` words.
fn join(high: &[u64], low: &[u64], len: usize) -> Words {
    let mut out = with_capacity(len + high.len())?;
    out.extend_from_slice(low);
    if !high.is_empty() {
        out.resize(len, 0);
        out.extend_from_slice(high);
    }
    trim(&mut out);
    Ok(out)
}

/// The words of `a` below and from the index `at`.
fn split(a: &[u64], at: usize) -> (&[u64], &[u64]) {
    let (low, high) = a.split_at(at.min(a.len()));
    (trimmed(low), high)
}

/// The quotient, which has at most the length of `b`, and the remainder. The highest bit of
/// `b` is `1`, and the quotient of the upper half of `a` is `0`.
fn divide_two_by_one(a: &[u64], b: &[u64]) -> Result<(Vec<u64>, Vec<u64>), NumericError> {
    if cmp(a, b).is_lt() {
        return Ok((Vec::new(), copy(a)?));
    }
    if b.len() < RECURSIVE_DIVISION_WORDS || !b.len().is_multiple_of(2) {
        return long_division(copy(a)?, b);
    }
    let half = b.len() / 2;
    let (low, upper) = split(a, half);
    let (q1, rem) = divide_three_by_two(upper, b)?;
    let (q0, rem) = divide_three_by_two(&join(&rem, low, half)?, b)?;
    Ok((join(&q1, &q0, half)?, rem))
}

/// Divides `a`, which has three halves of `b`, by `b`. The quotient has one half.
fn divide_three_by_two(a: &[u64], b: &[u64]) -> Result<(Vec<u64>, Vec<u64>), NumericError> {
    let half = b.len() / 2;
    let (a0, upper) = split(a, half);
    let (b0, b1) = split(b, half);
    let (mut quot, rem) = if cmp(split(upper, half).1, b1).is_lt() {
        divide_two_by_one(upper, b1)?
    } else {
        // The quotient is the largest with one half: `upper - (2^(64 * half) - 1) * b1`.
        let mut quot = zeros(half)?;
        quot.fill(u64::MAX);
        let shifted = join(b1, &[], half)?;
        (quot, sub(&add(upper, b1)?, &shifted)?)
    };
    let mut rem = join(&rem, a0, half)?;
    let product = mul(&quot, b0)?;
    // The quotient is at most 2 too large.
    while cmp(&rem, &product).is_lt() {
        rem = add(&rem, b)?;
        sub_assign(&mut quot, &[1]);
    }
    trim(&mut quot);
    Ok((quot, sub(&rem, &product)?))
}

/// Knuth's algorithm D. The highest bit of `b` is `1`, and `b` has two words or more.
fn long_division(mut a: Vec<u64>, b: &[u64]) -> Result<(Vec<u64>, Vec<u64>), NumericError> {
    let n = b.len();
    if cmp(&a, b).is_lt() {
        return Ok((Vec::new(), a));
    }
    a.try_reserve_exact(1)
        .map_err(|_| NumericError::OutOfMemory)?;
    a.push(0);
    let mut quot = zeros(a.len() - n)?;
    let (high, next) = (b[n - 1], b[n - 2]);
    for j in (0..quot.len()).rev() {
        let (mut q, mut rem) = if a[j + n] < high {
            let (q, rem) = div_word(a[j + n], a[j + n - 1], high);
            (q, u128::from(rem))
        } else {
            // The two highest words are equal.
            (u64::MAX, u128::from(high) + u128::from(a[j + n - 1]))
        };
        while rem <= u128::from(u64::MAX)
            && u128::from(q) * u128::from(next) > (rem << 64 | u128::from(a[j + n - 2]))
        {
            q -= 1;
            rem += u128::from(high);
        }
        let mut carry = 0;
        for (a, &b) in a[j..j + n].iter_mut().zip(b) {
            let product = u128::from(b) * u128::from(q) + u128::from(carry);
            let (diff, borrow) = a.overflowing_sub(product as u64);
            *a = diff;
            carry = (product >> 64) as u64 + u64::from(borrow);
        }
        let (diff, borrow) = a[j + n].overflowing_sub(carry);
        a[j + n] = diff;
        if borrow {
            q -= 1;
            let carry = add_assign(&mut a[j..j + n], b);
            a[j + n] = a[j + n].wrapping_add(u64::from(carry));
        }
        quot[j] = q;
    }
    trim(&mut quot);
    a.truncate(n);
    trim(&mut a);
    Ok((quot, a))
}

/// `10^19`, its square, and so on, up to the length that splits `len` words.
fn powers_of_ten(len: usize) -> Result<Vec<Vec<u64>>, NumericError> {
    let mut powers = vec![copy(&[CHUNK])?];
    while let Some(last) = powers.last()
        && last.len() * 2 <= len + 1
    {
        let next = mul(last, last)?;
        powers.push(next);
    }
    Ok(powers)
}

/// The decimal digits of `words`.
pub(super) fn to_decimal(words: &[u64]) -> Result<String, NumericError> {
    let mut out = String::new();
    // A word has less than 20 digits.
    out.try_reserve_exact(words.len() * 20 + 1)
        .map_err(|_| NumericError::OutOfMemory)?;
    if words.is_empty() {
        out.push('0');
        return Ok(out);
    }
    if words.len() < RECURSIVE_DECIMAL_WORDS {
        write_chunks(words, 0, &mut out)?;
        return Ok(out);
    }
    write_halves(words, 0, &powers_of_ten(words.len())?, &mut out)?;
    Ok(out)
}

/// Writes `words` with at least `width` digits.
fn write_halves(
    words: &[u64],
    width: usize,
    powers: &[Vec<u64>],
    out: &mut String,
) -> Result<(), NumericError> {
    let [lower @ .., power] = powers else {
        return write_chunks(words, width, out);
    };
    if words.len() < RECURSIVE_DECIMAL_WORDS {
        return write_chunks(words, width, out);
    }
    // `power` is `10^(19 * 2^k)`.
    let digits = DIGITS_PER_CHUNK << lower.len();
    if width == 0 && cmp(words, power).is_lt() {
        return write_halves(words, 0, lower, out);
    }
    let (high, low) = div_rem(words, power)?;
    write_halves(&high, width.saturating_sub(digits), lower, out)?;
    write_halves(&low, digits, lower, out)
}

fn write_chunks(words: &[u64], width: usize, out: &mut String) -> Result<(), NumericError> {
    use std::fmt::Write;

    let mut rest = copy(words)?;
    let mut chunks = with_capacity(words.len() + words.len() / 32 + 1)?;
    while !rest.is_empty() {
        chunks.push(div_assign_word(&mut rest, CHUNK));
    }
    let highest = chunks.pop().unwrap_or(0);
    let start = width.saturating_sub(chunks.len() * DIGITS_PER_CHUNK);
    let digits = highest.checked_ilog10().map_or(0, |log| log as usize + 1);
    // `write!` accepts a width of 16 bits only. The space is there, so that writing cannot fail.
    out.extend(std::iter::repeat_n('0', start.saturating_sub(digits)));
    if highest > 0 {
        let _ = write!(out, "{highest}");
    }
    for chunk in chunks.iter().rev() {
        let _ = write!(out, "{chunk:019}");
    }
    Ok(())
}

/// The value of the decimal digits `digits`.
pub(super) fn from_decimal(digits: &[u8]) -> Words {
    let len = digits.len().div_ceil(DIGITS_PER_CHUNK);
    if len < RECURSIVE_DECIMAL_WORDS {
        return read_chunks(digits);
    }
    read_halves(digits, &powers_of_ten(len)?)
}

fn read_halves(digits: &[u8], powers: &[Vec<u64>]) -> Words {
    let [lower @ .., power] = powers else {
        return read_chunks(digits);
    };
    if digits.len() < RECURSIVE_DECIMAL_WORDS * DIGITS_PER_CHUNK {
        return read_chunks(digits);
    }
    let Some(at) = digits.len().checked_sub(DIGITS_PER_CHUNK << lower.len()) else {
        return read_halves(digits, lower);
    };
    let (high, low) = digits.split_at(at);
    let high = mul(&read_halves(high, powers)?, power)?;
    add(&high, &read_halves(low, lower)?)
}

fn read_chunks(digits: &[u8]) -> Words {
    let mut out = with_capacity(digits.len() / DIGITS_PER_CHUNK + 1)?;
    for chunk in digits.rchunks(DIGITS_PER_CHUNK).rev() {
        let mut carry = chunk
            .iter()
            .fold(0, |n, digit| n * 10 + u64::from(digit - b'0'));
        for w in &mut out {
            let value = u128::from(*w) * u128::from(CHUNK) + u128::from(carry);
            *w = value as u64;
            carry = (value >> 64) as u64;
        }
        if carry != 0 {
            out.push(carry);
        }
    }
    Ok(out)
}
