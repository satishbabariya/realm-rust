//! Text output with the formats of a C++ `std::ostream`: `util::format`, descriptions and JSON use it.
//!
//! A stream in realm-core has the classic locale, and changes nothing but the precision and `std::scientific`.

/// What a `std::ostringstream` is in C++: the text so far, and how it writes a floating point number.
pub struct OStream {
    text: Vec<u8>,
    precision: usize,
    scientific: bool,
}

impl OStream {
    pub(crate) const fn new() -> Self {
        OStream { text: Vec::new(), precision: 6, scientific: false }
    }

    /// What `write` writes to a new stream.
    pub(crate) fn text_of(write: impl FnOnce(&mut OStream)) -> Vec<u8> {
        let mut out = OStream::new();
        write(&mut out);
        out.text
    }

    /// `precision(precision)`: returns the old one.
    pub(crate) fn set_precision(&mut self, precision: usize) -> usize {
        core::mem::replace(&mut self.precision, precision)
    }

    /// `out << std::scientific`
    pub(crate) fn set_scientific(&mut self) {
        self.scientific = true;
    }

    /// `out << bytes`
    pub(crate) fn write(&mut self, bytes: &[u8]) -> &mut Self {
        self.text.extend_from_slice(bytes);
        self
    }

    /// `out << c`
    pub(crate) fn put(&mut self, c: u8) -> &mut Self {
        self.text.push(c);
        self
    }

    /// `out << value`, for a signed integer.
    pub(crate) fn long(&mut self, value: i64) -> &mut Self {
        self.write(value.to_string().as_bytes())
    }

    /// `out << value`, for an unsigned integer.
    pub(crate) fn ulong(&mut self, value: u64) -> &mut Self {
        self.write(value.to_string().as_bytes())
    }

    /// `out << StringData`, where null is `None`.
    pub(crate) fn string_data(&mut self, string: Option<&[u8]>) -> &mut Self {
        self.write(string.unwrap_or(b"<null>"))
    }

    /// `out << std::quoted(text)`
    pub(crate) fn quoted(&mut self, text: &[u8]) -> &mut Self {
        self.put(b'"');
        for &c in text {
            if matches!(c, b'"' | b'\\') {
                self.put(b'\\');
            }
            self.put(c);
        }
        self.put(b'"')
    }

    /// `out << value`: `printf` with `%.*e` for a scientific stream, and else with `%.*g`.
    pub(crate) fn double(&mut self, value: f64) -> &mut Self {
        if !value.is_finite() {
            let sign: &[u8] = if value.is_sign_negative() { b"-" } else { b"" };
            return self.write(sign).write(if value.is_nan() { b"nan" } else { b"inf" });
        }
        if self.scientific {
            let text = scientific(value, self.precision);
            return self.write(text.as_bytes());
        }
        let digits = self.precision.max(1);
        let rounded = format!("{:.*e}", digits - 1, value);
        let (mantissa, exponent) = split_exponent(&rounded);
        let text = match usize::try_from(exponent) {
            Ok(exponent) if exponent >= digits => with_exponent(without_zeros(mantissa), exponent as i32),
            Err(_) if exponent < -4 => with_exponent(without_zeros(mantissa), exponent),
            _ => {
                let decimals = (digits as i32 - 1 - exponent) as usize;
                without_zeros(&format!("{value:.decimals$}")).to_owned()
            }
        };
        self.write(text.as_bytes())
    }
}

/// `%.*e`
fn scientific(value: f64, precision: usize) -> String {
    let text = format!("{value:.precision$e}");
    let (mantissa, exponent) = split_exponent(&text);
    with_exponent(mantissa, exponent)
}

/// The two parts of what `{:e}` writes.
fn split_exponent(text: &str) -> (&str, i32) {
    let (mantissa, exponent) = text.split_once('e').expect("the text has an exponent");
    (mantissa, exponent.parse().expect("the exponent is a number"))
}

/// C writes the sign of an exponent, and at least two digits.
fn with_exponent(mantissa: &str, exponent: i32) -> String {
    let sign = if exponent < 0 { '-' } else { '+' };
    format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs())
}

/// The number without the zeros at the end of its fraction.
fn without_zeros(number: &str) -> &str {
    if number.contains('.') { number.trim_end_matches('0').trim_end_matches('.') } else { number }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_env = "gnu")]
    fn printf(format: &core::ffi::CStr, precision: usize, value: f64) -> String {
        let mut buffer = [0; 512];
        // SAFETY: the format takes an `int` and a `double`, and the buffer has this size.
        let len = unsafe { libc::snprintf(buffer.as_mut_ptr().cast(), buffer.len(), format.as_ptr(), precision as i32, value) };
        String::from_utf8(buffer[..len as usize].to_vec()).unwrap()
    }

    /// As in the C library of GNU, which the C++ code has on Linux. That of macOS shows no sign of a NaN, and 99.6 as `1.0e+02`.
    #[test]
    #[cfg(target_env = "gnu")]
    fn numbers_are_as_in_c() {
        let mut values = vec![0.0, -0.0, 0.5, 2.5, 0.125, 0.375, 1e5, 1e6, 999_999.5, 9_999_995.0, 1e-4, 1e-5, 99_999_950.0];
        values.extend([0.1 + 0.2, 1.0 / 3.0, f64::MAX, f64::MIN_POSITIVE, 5e-324, f64::INFINITY, f64::NAN, -f64::NAN]);
        // Halves of the last digit, which are exact in binary.
        values.extend((0..2000).map(|n| f64::from(n) / 16.0));
        values.extend((0..2000).map(|n| f64::from(n) * 5.0e5));
        let mut bits = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..20_000 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            values.push(f64::from_bits(bits));
            values.push(f64::from(f32::from_bits(bits as u32)));
        }
        for value in values {
            for precision in [1, 2, 6, 7, 9, 16, 17] {
                let mut out = OStream::new();
                out.set_precision(precision);
                assert_eq!(String::from_utf8_lossy(&out.double(value).text), printf(c"%.*g", precision, value));
                out.text.clear();
                out.set_scientific();
                assert_eq!(String::from_utf8_lossy(&out.double(value).text), printf(c"%.*e", precision, value));
            }
        }
    }

    #[test]
    fn quotes_are_escaped() {
        assert_eq!(OStream::text_of(|out| _ = out.quoted(b"a\"b\\c")), b"\"a\\\"b\\\\c\"");
        assert_eq!(OStream::text_of(|out| _ = out.string_data(None).put(b' ').string_data(Some(b""))), b"<null> ");
    }
}
