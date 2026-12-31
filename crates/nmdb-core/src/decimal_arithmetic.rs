//! Decimal floating-point arithmetic, as in IEEE 754-2008: what `decimal128.rs` needs from Intel's decimal library.
//!
//! The results have the same bits as those of the library, in the format that it calls BID. Everything is computed exactly
//! with 256-bit integers, and then rounded once, to the nearest number and to an even digit in the middle between two.

#![forbid(unsafe_code)]

use core::cmp::Ordering;

/// The bits of a number, with the low word first.
pub(crate) type Bits = [u64; 2];

const SIGN: u64 = 1 << 63;
/// All of these are set in the high word of an infinity or NaN.
const INFINITY: u64 = 0x7800_0000_0000_0000;
/// All of these are set in the high word of a NaN.
const NAN: u64 = 0x7c00_0000_0000_0000;
const SIGNALING_NAN: u64 = 0x7e00_0000_0000_0000;
/// If both are set, the coefficient is too large for the format, and the exponent is two bits further right.
const LARGE_COEFFICIENT: u64 = 0x6000_0000_0000_0000;
const COEFFICIENT_BITS: u32 = 113;
const EXPONENT_MASK: u64 = 0x3fff;
const BIAS: i32 = 6176;
/// The digits of the largest payload of a NaN.
const PAYLOAD_DIGITS: usize = 33;
const PAYLOAD_BITS: u32 = 110;

// ---------------------------------------------------------------------------
// Integers with 256 bits
// ---------------------------------------------------------------------------

/// An integer with 256 bits, with the low word first.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Wide([u64; 4]);

impl From<u128> for Wide {
    fn from(value: u128) -> Self {
        Wide([value as u64, (value >> 64) as u64, 0, 0])
    }
}

impl PartialOrd for Wide {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Wide {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.iter().rev().cmp(other.0.iter().rev())
    }
}

/// The powers of ten that fit in 256 bits.
static POWERS: [Wide; 78] = {
    let mut powers = [Wide([1, 0, 0, 0]); 78];
    let mut i = 1;
    while i < powers.len() {
        powers[i] = powers[i - 1].times(10);
        i += 1;
    }
    powers
};

const fn power(exponent: usize) -> u128 {
    10u128.pow(exponent as u32)
}

impl Wide {
    const ZERO: Self = Wide([0; 4]);

    /// `self * factor`, which must fit.
    const fn times(self, factor: u64) -> Self {
        let mut words = self.0;
        let (mut i, mut carry) = (0, 0);
        while i < words.len() {
            let word = words[i] as u128 * factor as u128 + carry;
            words[i] = word as u64;
            carry = word >> 64;
            i += 1;
        }
        assert!(carry == 0);
        Wide(words)
    }

    fn product(a: u128, b: u128) -> Self {
        let high = Wide::from(a).times((b >> 64) as u64).0;
        assert!(high[3] == 0);
        Wide::from(a).times(b as u64).plus(Wide([0, high[0], high[1], high[2]]))
    }

    /// `self * 10^exponent`, which must fit.
    fn scaled(mut self, exponent: usize) -> Self {
        for _ in 0..exponent / 19 {
            self = self.times(10u64.pow(19));
        }
        self.times(10u64.pow((exponent % 19) as u32))
    }

    fn plus(self, other: Self) -> Self {
        let mut carry = 0;
        let sum = core::array::from_fn(|i| {
            let word = u128::from(self.0[i]) + u128::from(other.0[i]) + carry;
            carry = word >> 64;
            word as u64
        });
        assert!(carry == 0);
        Wide(sum)
    }

    /// `self - other`, which must not be negative.
    fn minus(self, other: Self) -> Self {
        let mut borrow = false;
        let difference = core::array::from_fn(|i| {
            let (word, first) = self.0[i].overflowing_sub(other.0[i]);
            let (word, second) = word.overflowing_sub(borrow.into());
            borrow = first || second;
            word
        });
        assert!(!borrow);
        Wide(difference)
    }

    /// The quotient and the remainder.
    fn divided(self, divisor: u64) -> (Self, u64) {
        let mut words = self.0;
        let mut rest = 0;
        for word in words.iter_mut().rev() {
            let value = u128::from(rest) << 64 | u128::from(*word);
            *word = (value / u128::from(divisor)) as u64;
            rest = (value % u128::from(divisor)) as u64;
        }
        (Wide(words), rest)
    }

    fn bits(self) -> u32 {
        self.0.iter().rposition(|word| *word != 0).map_or(0, |i| 64 * (i as u32 + 1) - self.0[i].leading_zeros())
    }

    /// How many digits it has. 0 for zero.
    fn digits(self) -> usize {
        // 1233 / 4096 is a bit more than the logarithm of 2.
        let estimate = ((self.bits() * 1233) >> 12) as usize;
        estimate + usize::from(self >= POWERS[estimate] && self != Self::ZERO)
    }

    /// The value, which must have at most 128 bits.
    fn low(self) -> u128 {
        assert!(self.0[2] == 0 && self.0[3] == 0);
        u128::from(self.0[1]) << 64 | u128::from(self.0[0])
    }

    /// The quotient, and whether there is a remainder. The divisor must have less than 128 bits, and not be 0.
    fn quotient(self, divisor: u128) -> (Self, bool) {
        if let Ok(divisor) = u64::try_from(divisor) {
            let (quotient, rest) = self.divided(divisor);
            return (quotient, rest != 0);
        }
        let (mut quotient, mut rest) = (Self::ZERO, 0u128);
        for bit in (0..self.bits()).rev() {
            let (word, bit) = ((bit / 64) as usize, bit % 64);
            rest = rest << 1 | u128::from(self.0[word] >> bit & 1);
            if rest >= divisor {
                rest -= divisor;
                quotient.0[word] |= 1 << bit;
            }
        }
        (quotient, rest != 0)
    }

    /// Without the last `count` digits, and whether one of them was not 0.
    fn without_digits(mut self, count: usize) -> (Self, bool) {
        let mut inexact = false;
        let mut left = count;
        while left > 0 && self != Self::ZERO {
            let now = left.min(19);
            let (quotient, rest) = self.divided(10u64.pow(now as u32));
            (self, inexact, left) = (quotient, inexact || rest != 0, left - now);
        }
        (self, inexact)
    }

    /// Without the last `count` digits, rounded, and whether that changed the value. `rest` says that the exact value is a bit
    /// larger.
    fn rounded(self, count: usize, rest: bool) -> (Self, bool) {
        if count == 0 {
            // The callers have more digits than the result if there is a rest.
            return (self, rest);
        }
        let (value, inexact) = self.without_digits(count - 1);
        let rest = rest || inexact;
        let (value, digit) = value.divided(10);
        let is_up = digit > 5 || (digit == 5 && (rest || value.0[0] & 1 == 1));
        (if is_up { value.plus(Wide::from(1)) } else { value }, rest || digit != 0)
    }
}

// ---------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------

/// The limits of a format. Exponents are those in the format, which are never negative.
struct Format {
    digits: usize,
    max_exponent: i32,
    /// What the exponent of an integer is.
    bias: i32,
}

const DECIMAL_32: Format = Format { digits: 7, max_exponent: 191, bias: 101 };
const DECIMAL_64: Format = Format { digits: 16, max_exponent: 767, bias: 398 };
const DECIMAL_128: Format = Format { digits: 34, max_exponent: 12287, bias: BIAS };

/// A number that is not infinite or NaN: `coefficient * 10^(exponent - BIAS)`.
#[derive(Clone, Copy)]
struct Finite {
    is_negative: bool,
    coefficient: u128,
    exponent: i32,
}

enum Number {
    Finite(Finite),
    Infinite { is_negative: bool },
    /// The bits are those of a NaN that is not signaling and has a valid payload.
    Nan(Bits),
}

/// What [`round`] makes of a value.
enum Rounded {
    /// The coefficient and the exponent.
    Finite(u128, i32),
    /// As `Finite`, but the value is less than the smallest number with all digits, and had to be rounded.
    Underflow(u128, i32),
    Overflow,
}

/// The number of the format next to `coefficient * 10^exponent`, or to a bit more if there is a `rest`.
fn round(coefficient: Wide, exponent: i32, rest: bool, format: &Format) -> Rounded {
    let too_many = coefficient.digits() as i32 - format.digits as i32;
    let dropped = too_many.max(-exponent).max(0);
    let (rounded, inexact) = coefficient.rounded(dropped as usize, rest);
    let is_tiny = -exponent > too_many;
    let mut coefficient = rounded.low();
    let mut exponent = exponent + dropped;
    if coefficient == power(format.digits) {
        coefficient /= 10;
        exponent += 1;
    }
    if coefficient == 0 {
        exponent = exponent.min(format.max_exponent);
    }
    while exponent > format.max_exponent && coefficient < power(format.digits - 1) {
        coefficient *= 10;
        exponent -= 1;
    }
    if exponent > format.max_exponent {
        Rounded::Overflow
    } else if is_tiny && inexact {
        Rounded::Underflow(coefficient, exponent)
    } else {
        Rounded::Finite(coefficient, exponent)
    }
}

impl Number {
    fn unpack(bits: Bits) -> Self {
        let [low, high] = bits;
        let is_negative = high & SIGN != 0;
        let all_bits = u128::from(high) << 64 | u128::from(low);
        if high & NAN == NAN {
            let payload = all_bits & ((1 << PAYLOAD_BITS) - 1);
            let payload = if payload < power(PAYLOAD_DIGITS) { payload } else { 0 };
            return Number::Nan([payload as u64, high & (SIGN | NAN) | (payload >> 64) as u64]);
        }
        if high & INFINITY == INFINITY {
            return Number::Infinite { is_negative };
        }
        if high & LARGE_COEFFICIENT == LARGE_COEFFICIENT {
            return Number::Finite(Finite { is_negative, coefficient: 0, exponent: (high >> 47 & EXPONENT_MASK) as i32 });
        }
        let coefficient = all_bits & ((1 << COEFFICIENT_BITS) - 1);
        let coefficient = if coefficient < power(DECIMAL_128.digits) { coefficient } else { 0 };
        Number::Finite(Finite { is_negative, coefficient, exponent: (high >> 49 & EXPONENT_MASK) as i32 })
    }
}

fn sign(is_negative: bool) -> u64 {
    if is_negative { SIGN } else { 0 }
}

fn infinity(is_negative: bool) -> Bits {
    [0, sign(is_negative) | INFINITY]
}

const NO_NUMBER: Bits = [0, NAN];

impl Finite {
    fn pack(self) -> Bits {
        let high = sign(self.is_negative) | (self.exponent as u64) << 49 | (self.coefficient >> 64) as u64;
        [self.coefficient as u64, high]
    }
}

/// The number next to a value.
fn pack_rounded(is_negative: bool, coefficient: Wide, exponent: i32, rest: bool) -> Bits {
    match round(coefficient, exponent, rest, &DECIMAL_128) {
        Rounded::Finite(coefficient, exponent) | Rounded::Underflow(coefficient, exponent) => {
            Finite { is_negative, coefficient, exponent }.pack()
        }
        Rounded::Overflow => infinity(is_negative),
    }
}

// ---------------------------------------------------------------------------
// Arithmetic
// ---------------------------------------------------------------------------

pub(crate) fn add(x: Bits, y: Bits) -> Bits {
    match (Number::unpack(x), Number::unpack(y)) {
        (Number::Nan(nan), _) | (_, Number::Nan(nan)) => nan,
        (Number::Infinite { is_negative: x }, Number::Infinite { is_negative: y }) if x != y => NO_NUMBER,
        (Number::Infinite { is_negative }, _) | (_, Number::Infinite { is_negative }) => infinity(is_negative),
        (Number::Finite(x), Number::Finite(y)) => add_finite(x, y),
    }
}

pub(crate) fn subtract(x: Bits, y: Bits) -> Bits {
    // The sign of a NaN stays.
    let is_nan = y[1] & NAN == NAN;
    add(x, if is_nan { y } else { [y[0], y[1] ^ SIGN] })
}

/// The exponent of the result is the lower one, as far as the digits allow it.
fn add_finite(x: Finite, y: Finite) -> Bits {
    let (high, low) = if x.exponent >= y.exponent { (x, y) } else { (y, x) };
    if high.coefficient == 0 {
        let is_negative = if low.coefficient == 0 { x.is_negative && y.is_negative } else { low.is_negative };
        return Finite { is_negative, ..low }.pack();
    }
    // With so many zeros, the result has at least two digits more than fit. What is further right only matters for being there.
    const MAX_ZEROS: usize = 36;
    let distance = (high.exponent - low.exponent) as usize;
    let zeros = distance.min(MAX_ZEROS);
    let a = Wide::from(high.coefficient).scaled(zeros);
    let (b, rest) = Wide::from(low.coefficient).without_digits(distance - zeros);
    let exponent = high.exponent - zeros as i32;
    if high.is_negative == low.is_negative {
        return pack_rounded(high.is_negative, a.plus(b), exponent, rest);
    }
    match a.cmp(&b) {
        // `a` is larger if there is a rest.
        Ordering::Greater => pack_rounded(high.is_negative, a.minus(b).minus(Wide::from(u128::from(rest))), exponent, rest),
        Ordering::Less => pack_rounded(low.is_negative, b.minus(a), exponent, false),
        Ordering::Equal => Finite { is_negative: false, coefficient: 0, exponent }.pack(),
    }
}

pub(crate) fn multiply(x: Bits, y: Bits) -> Bits {
    let is_negative = (x[1] ^ y[1]) & SIGN != 0;
    match (Number::unpack(x), Number::unpack(y)) {
        (Number::Nan(nan), _) | (_, Number::Nan(nan)) => nan,
        (Number::Finite(zero), Number::Infinite { .. }) | (Number::Infinite { .. }, Number::Finite(zero))
            if zero.coefficient == 0 =>
        {
            NO_NUMBER
        }
        (Number::Infinite { .. }, _) | (_, Number::Infinite { .. }) => infinity(is_negative),
        (Number::Finite(x), Number::Finite(y)) => {
            let product = Wide::product(x.coefficient, y.coefficient);
            pack_rounded(is_negative, product, x.exponent + y.exponent - BIAS, false)
        }
    }
}

pub(crate) fn divide(x: Bits, y: Bits) -> Bits {
    let is_negative = (x[1] ^ y[1]) & SIGN != 0;
    match (Number::unpack(x), Number::unpack(y)) {
        (Number::Nan(nan), _) | (_, Number::Nan(nan)) => nan,
        (Number::Infinite { .. }, Number::Infinite { .. }) => NO_NUMBER,
        (Number::Infinite { .. }, _) => infinity(is_negative),
        (_, Number::Infinite { .. }) => [0, sign(is_negative)],
        (Number::Finite(x), Number::Finite(y)) => match (x.coefficient, y.coefficient) {
            (0, 0) => NO_NUMBER,
            (_, 0) => infinity(is_negative),
            _ => divide_finite(is_negative, x, y),
        },
    }
}

/// An exact quotient has the difference of the exponents, or the next lower one that has enough digits.
fn divide_finite(is_negative: bool, x: Finite, y: Finite) -> Bits {
    let exponent = x.exponent - y.exponent + BIAS;
    if x.coefficient == 0 {
        return pack_rounded(is_negative, Wide::ZERO, exponent, false);
    }
    let (dividend, divisor) = (Wide::from(x.coefficient), Wide::from(y.coefficient));
    // The quotient has at least one digit more than fit.
    let zeros = DECIMAL_128.digits + 1 + divisor.digits() - dividend.digits();
    let (mut quotient, rest) = dividend.scaled(zeros).quotient(y.coefficient);
    let mut exponent = exponent - zeros as i32;
    if !rest {
        for _ in 0..zeros {
            let (shorter, digit) = quotient.divided(10);
            if digit != 0 {
                break;
            }
            quotient = shorter;
            exponent += 1;
        }
    }
    pack_rounded(is_negative, quotient, exponent, rest)
}

/// `x`, rounded to the exponent of `y`. NaN if it has too many digits then.
pub(crate) fn quantize(x: Bits, y: Bits) -> Bits {
    let (x, y) = match (Number::unpack(x), Number::unpack(y)) {
        (Number::Nan(nan), _) | (_, Number::Nan(nan)) => return nan,
        (Number::Infinite { is_negative }, Number::Infinite { .. }) => return infinity(is_negative),
        (Number::Finite(x), Number::Finite(y)) => (x, y),
        _ => return NO_NUMBER,
    };
    let distance = x.exponent - y.exponent;
    let coefficient = Wide::from(x.coefficient);
    let coefficient = match usize::try_from(distance) {
        Ok(_) if x.coefficient == 0 => coefficient,
        Ok(zeros) if zeros + coefficient.digits() > DECIMAL_128.digits => return NO_NUMBER,
        Ok(zeros) => coefficient.scaled(zeros),
        Err(_) => coefficient.rounded(distance.unsigned_abs() as usize, false).0,
    };
    Finite { coefficient: coefficient.low(), exponent: y.exponent, ..x }.pack()
}

/// The order of two numbers. `None` if one is a NaN.
pub(crate) fn compare(x: Bits, y: Bits) -> Option<Ordering> {
    /// The sign, and 2 for what is larger than all numbers.
    fn rank(number: &Number) -> Option<i32> {
        let (is_negative, rank) = match number {
            Number::Nan(_) => return None,
            Number::Infinite { is_negative } => (*is_negative, 2),
            Number::Finite(number) => (number.is_negative, i32::from(number.coefficient != 0)),
        };
        Some(if is_negative { -rank } else { rank })
    }
    let (x, y) = (Number::unpack(x), Number::unpack(y));
    let ranks = (rank(&x)?, rank(&y)?);
    let (Number::Finite(x), Number::Finite(y), Ordering::Equal) = (x, y, ranks.0.cmp(&ranks.1)) else {
        return Some(ranks.0.cmp(&ranks.1));
    };
    if ranks.0 == 0 {
        return Some(Ordering::Equal);
    }
    let distance = x.exponent.abs_diff(y.exponent) as usize;
    let (a, b) = (Wide::from(x.coefficient), Wide::from(y.coefficient));
    // More zeros than this cannot be made up for by the other coefficient.
    let zeros = distance.min(DECIMAL_128.digits);
    let order = if x.exponent >= y.exponent { a.scaled(zeros).cmp(&b) } else { a.cmp(&b.scaled(zeros)) };
    Some(if x.is_negative { order.reverse() } else { order })
}

// ---------------------------------------------------------------------------
// Conversions
// ---------------------------------------------------------------------------

/// The integer part, if it fits.
pub(crate) fn to_i64(x: Bits) -> Option<i64> {
    let Number::Finite(x) = Number::unpack(x) else { return None };
    let coefficient = Wide::from(x.coefficient);
    let integer = match usize::try_from(x.exponent - BIAS) {
        _ if x.coefficient == 0 => 0,
        Ok(zeros) if zeros + coefficient.digits() > 19 => return None,
        Ok(zeros) => coefficient.scaled(zeros).low(),
        Err(_) => coefficient.without_digits((BIAS - x.exponent) as usize).0.low(),
    };
    let integer = i128::try_from(integer).ok()?;
    i64::try_from(if x.is_negative { -integer } else { integer }).ok()
}

/// The coefficient and the exponent in a smaller format. `None` if the number is too large or too small for it.
fn narrow(x: Finite, format: &Format) -> Option<(u128, i32)> {
    match round(Wide::from(x.coefficient), x.exponent - BIAS + format.bias, false, format) {
        Rounded::Finite(coefficient, exponent) => Some((coefficient, exponent)),
        Rounded::Underflow(..) | Rounded::Overflow => None,
    }
}

/// The sign, and what makes an infinity or a NaN, for the high bits of a smaller format.
fn special_bits(high: u64) -> u64 {
    high & (SIGN | NAN)
}

/// The number as a `Decimal32`, rounded. `None` if it is too large or too small, or a signaling NaN.
pub(crate) fn to_decimal_32(x: Bits) -> Option<u32> {
    let is_signaling = x[1] & SIGNALING_NAN == SIGNALING_NAN;
    match Number::unpack(x) {
        _ if is_signaling => None,
        Number::Nan([low, high]) => {
            let payload = (u128::from(high) << 64 | u128::from(low)) & ((1 << PAYLOAD_BITS) - 1);
            Some((special_bits(high) >> 32) as u32 | (payload / power(PAYLOAD_DIGITS - 6)) as u32)
        }
        Number::Infinite { is_negative } => Some((infinity(is_negative)[1] >> 32) as u32),
        Number::Finite(number) => {
            let (coefficient, exponent) = narrow(number, &DECIMAL_32)?;
            let (coefficient, exponent) = (coefficient as u32, exponent as u32);
            let bits = if coefficient < 1 << 23 {
                exponent << 23 | coefficient
            } else {
                0x6000_0000 | exponent << 21 | (coefficient & 0x1f_ffff)
            };
            Some((sign(number.is_negative) >> 32) as u32 | bits)
        }
    }
}

/// The number as a `Decimal64`, as [`to_decimal_32`].
pub(crate) fn to_decimal_64(x: Bits) -> Option<u64> {
    let is_signaling = x[1] & SIGNALING_NAN == SIGNALING_NAN;
    match Number::unpack(x) {
        _ if is_signaling => None,
        Number::Nan([low, high]) => {
            let payload = (u128::from(high) << 64 | u128::from(low)) & ((1 << PAYLOAD_BITS) - 1);
            Some(special_bits(high) | (payload / power(PAYLOAD_DIGITS - 15)) as u64)
        }
        Number::Infinite { is_negative } => Some(infinity(is_negative)[1]),
        Number::Finite(number) => {
            let (coefficient, exponent) = narrow(number, &DECIMAL_64)?;
            let (coefficient, exponent) = (coefficient as u64, exponent as u64);
            let bits = if coefficient < 1 << 53 {
                exponent << 53 | coefficient
            } else {
                0x6000_0000_0000_0000 | exponent << 51 | (coefficient & 0x7_ffff_ffff_ffff)
            };
            Some(sign(number.is_negative) | bits)
        }
    }
}

/// An infinity or a NaN of a smaller format. The payload has `digits` digits there, and is 0 if it is larger.
fn widen_special(high: u64, payload: u64, digits: usize) -> Bits {
    if high & NAN != NAN {
        return infinity(high & SIGN != 0);
    }
    let payload = if payload < 10u64.pow(digits as u32) { payload } else { 0 };
    let payload = u128::from(payload) * power(PAYLOAD_DIGITS - digits);
    [payload as u64, special_bits(high) | (payload >> 64) as u64]
}

/// The number of a smaller format. A coefficient that is too large is 0.
fn widen(is_negative: bool, coefficient: u64, exponent: u64, format: &Format) -> Bits {
    let coefficient = if u128::from(coefficient) < power(format.digits) { coefficient } else { 0 };
    Finite { is_negative, coefficient: coefficient.into(), exponent: exponent as i32 - format.bias + BIAS }.pack()
}

pub(crate) fn from_decimal_32(x: u32) -> Bits {
    let high = u64::from(x) << 32;
    let is_negative = high & SIGN != 0;
    if high & INFINITY == INFINITY {
        widen_special(high, u64::from(x & 0xf_ffff), 6)
    } else if high & LARGE_COEFFICIENT == LARGE_COEFFICIENT {
        widen(is_negative, u64::from(0x80_0000 | x & 0x1f_ffff), u64::from(x >> 21 & 0xff), &DECIMAL_32)
    } else {
        widen(is_negative, u64::from(x & 0x7f_ffff), u64::from(x >> 23 & 0xff), &DECIMAL_32)
    }
}

pub(crate) fn from_decimal_64(x: u64) -> Bits {
    let is_negative = x & SIGN != 0;
    if x & INFINITY == INFINITY {
        widen_special(x, x & 0x3_ffff_ffff_ffff, 15)
    } else if x & LARGE_COEFFICIENT == LARGE_COEFFICIENT {
        widen(is_negative, 0x20_0000_0000_0000 | x & 0x7_ffff_ffff_ffff, x >> 51 & 0x3ff, &DECIMAL_64)
    } else {
        widen(is_negative, x & 0x1f_ffff_ffff_ffff, x >> 53 & 0x3ff, &DECIMAL_64)
    }
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// The number that is a text such as `-1.5E+3`, `Inf` or `NaN`. NaN if it is none.
///
/// What comes after an exponent is ignored, as in the library.
pub(crate) fn parse(text: &[u8]) -> Bits {
    let blanks = text.iter().take_while(|byte| matches!(byte, b' ' | b'\t')).count();
    let text = &text[blanks..];
    let is_word = |text: &[u8], word: &[u8]| text.eq_ignore_ascii_case(word);
    let is_infinity = |text: &[u8]| is_word(text, b"inf") || is_word(text, b"infinity");
    let is_signaling = |text: &[u8]| text.get(..4).is_some_and(|start| is_word(start, b"snan"));
    let Some(first @ (b'.' | b'-' | b'+' | b'0'..=b'9')) = text.first().copied() else {
        return match text {
            _ if is_infinity(text) => infinity(false),
            _ if is_signaling(text) => [0, SIGNALING_NAN],
            _ => NO_NUMBER,
        };
    };
    // The library looks for these words after a digit or a point, too.
    let is_negative = first == b'-';
    if is_infinity(&text[1..]) {
        return if matches!(first, b'-' | b'+') { infinity(is_negative) } else { NO_NUMBER };
    }
    if is_signaling(&text[1..]) {
        return [0, sign(is_negative) | SIGNALING_NAN];
    }
    let text = if matches!(first, b'-' | b'+') { &text[1..] } else { text };
    if !matches!(text.first(), Some(b'.' | b'0'..=b'9')) {
        return [0, sign(is_negative) | NAN];
    }
    parse_number(is_negative, text)
}

/// A text that starts with a digit or a point.
fn parse_number(is_negative: bool, text: &[u8]) -> Bits {
    // The digits from the first one that is not 0, and how many digits are after the point.
    let (mut digits, mut decimals) = (Vec::new(), 0i32);
    let (mut has_point, mut last) = (false, b'-');
    let mut rest = text;
    while let [byte @ (b'.' | b'0'..=b'9'), after @ ..] = rest {
        match byte {
            // The library gives the sign to the NaN only if the second point is after a 0 at the start.
            b'.' if has_point => return [0, NAN | sign(is_negative && last == b'0' && digits.is_empty())],
            b'.' => has_point = true,
            digit => {
                decimals += i32::from(has_point);
                if *digit != b'0' || !digits.is_empty() {
                    digits.push(digit - b'0');
                }
            }
        }
        last = *byte;
        rest = after;
    }
    let exponent = match rest {
        [] => 0,
        [b'e' | b'E', after @ ..] => match parse_exponent(after) {
            Some(exponent) => exponent,
            None => return NO_NUMBER,
        },
        _ => return NO_NUMBER,
    };

    let kept = digits.len().min(DECIMAL_128.digits);
    let coefficient = digits[..kept].iter().fold(0, |value, digit| value * 10 + u128::from(*digit));
    let exponent = exponent + BIAS - decimals + (digits.len() - kept) as i32;
    let dropped = &digits[kept..];
    let is_rest = |digits: &[u8]| digits.iter().any(|digit| *digit != 0);
    if exponent < 0 {
        // The number is too small to have all digits, so it is rounded only once, below. With 33 digits less, the library forgets the
        // rest if the first digits are large.
        let is_forgotten = exponent == 1 - DECIMAL_128.digits as i32 && coefficient / power(17) > 5 * power(16);
        return pack_rounded(is_negative, Wide::from(coefficient), exponent, is_rest(dropped) && !is_forgotten);
    }
    let is_up = match dropped {
        [] => false,
        [5, others @ ..] => coefficient & 1 == 1 || is_rest(others),
        [digit, ..] => *digit > 5,
    };
    pack_rounded(is_negative, Wide::from(coefficient + u128::from(is_up)), exponent, false)
}

/// The number after an `E`. At most 7 digits count. Of the zeros at the start, only the first is one of them.
fn parse_exponent(text: &[u8]) -> Option<i32> {
    let (is_negative, text) = match text {
        [b'-', after @ ..] => (true, after),
        [b'+', after @ ..] => (false, after),
        _ => (false, text),
    };
    let first = text.first().filter(|byte| byte.is_ascii_digit())?;
    let max_digits = if *first == b'0' { 6 } else { 7 };
    let digits = text.iter().take_while(|byte| byte.is_ascii_digit()).skip_while(|byte| **byte == b'0');
    let value = digits.take(max_digits).fold(0, |value, digit| value * 10 + i32::from(digit - b'0'));
    Some(if is_negative { -value } else { value })
}

/// The number with all digits of the coefficient, such as `-15E+2`.
pub(crate) fn to_text(x: Bits) -> String {
    let sign = if x[1] & SIGN != 0 { '-' } else { '+' };
    match Number::unpack(x) {
        Number::Nan(_) if x[1] & SIGNALING_NAN == SIGNALING_NAN => format!("{sign}SNaN"),
        Number::Nan(_) => format!("{sign}NaN"),
        Number::Infinite { .. } => format!("{sign}Inf"),
        Number::Finite(number) => format!("{sign}{}E{:+}", number.coefficient, number.exponent - BIAS),
    }
}

/// The largest `n` for which `2^n` is at most the magnitude of `val`, which must not be 0, infinite or NaN.
pub(crate) fn base2_exponent(val: f64) -> i32 {
    let bits = val.abs().to_bits();
    match (bits >> 52) as i32 {
        // A number with a smaller exponent than the others have.
        0 => bits.ilog2() as i32 - 1074,
        exponent => exponent - 1023,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base2_exponents() {
        let largest_subnormal = f64::MIN_POSITIVE.next_down();
        for (value, exponent) in [
            (1.0, 0),
            (-1.5, 0),
            (0.75, -1),
            (8.0, 3),
            (f64::MAX, 1023),
            (f64::MIN_POSITIVE, -1022),
            (largest_subnormal, -1023),
            (5e-324, -1074),
        ] {
            assert_eq!(base2_exponent(value), exponent, "{value}");
        }
    }

    fn number(text: &str) -> Bits {
        parse(text.as_bytes())
    }

    #[track_caller]
    fn check(result: Bits, text: &str) {
        assert_eq!(to_text(result), text);
    }

    #[test]
    fn exact_results_keep_the_exponent() {
        check(add(number("1.20"), number("2.3")), "+350E-2");
        check(subtract(number("1.0"), number("1.00")), "+0E-2");
        check(multiply(number("1.20"), number("-3")), "-360E-2");
        check(divide(number("1.20"), number("0.4")), "+30E-1");
        check(divide(number("1"), number("8")), "+125E-3");
    }

    #[test]
    fn others_are_rounded_to_34_digits() {
        check(divide(number("2"), number("3")), "+6666666666666666666666666666666667E-34");
        check(add(number("1E40"), number("-1")), "+1000000000000000000000000000000000E+7");
        check(subtract(number("1E33"), number("0.3")), "+9999999999999999999999999999999997E-1");
        check(number("12345678901234567890123456789012345"), "+1234567890123456789012345678901234E+1");
        check(number("12345678901234567890123456789012355"), "+1234567890123456789012345678901236E+1");
    }

    #[test]
    fn limits() {
        check(multiply(number("1E6144"), number("10")), "+Inf");
        check(number("1E6144"), "+1000000000000000000000000000000000E+6111");
        check(number("-15E-6177"), "-2E-6176");
        // The exponent is 100000, without the last digit.
        check(number(&format!("0.{}1E01000000", "0".repeat(99_999))), "+1E+0");
        check(divide(number("1"), number("-0")), "-Inf");
        check(divide(number("0"), number("0")), "+NaN");
        check(add(number("Inf"), number("-Inf")), "+NaN");
        assert_eq!((to_i64(number("-9223372036854775808.9")), to_i64(number("9223372036854775808"))), (Some(i64::MIN), None));
    }

    #[test]
    fn smaller_formats() {
        for text in ["+15E-1", "-9999999E+90", "+0E+3", "-Inf", "+NaN"] {
            check(from_decimal_32(to_decimal_32(number(text)).unwrap()), text);
            check(from_decimal_64(to_decimal_64(number(text)).unwrap()), text);
        }
        check(from_decimal_32(to_decimal_32(number("12345678")).unwrap()), "+1234568E+1");
        assert_eq!((to_decimal_32(number("1E97")), to_decimal_32(number("11E-102"))), (None, None));
    }

    #[test]
    fn order() {
        let ascending = ["-Inf", "-2", "-1.5", "0", "1E-6176", "1", "1.01", "1E3", "Inf"];
        for (i, a) in ascending.iter().enumerate() {
            for (j, b) in ascending.iter().enumerate() {
                assert_eq!(compare(number(a), number(b)), Some(i.cmp(&j)), "{a} {b}");
            }
        }
        assert_eq!(compare(number("1.0"), number("1.00")), Some(Ordering::Equal));
        assert_eq!(compare(number("NaN"), number("1")), None);
    }
}
