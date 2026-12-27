//! Port of `upstream/src/realm/decimal128.cpp`: `realm::Decimal128`.
//!
//! The arithmetic itself stays in Intel's BID library (`__bid128_*`, linked
//! from librealm.a exactly as the C++ links it). This unit is the glue
//! around it, plus `realm_binary64_to_bid128`, the library's
//! `binary64_to_bid128` with its macros expanded, which upstream copied in
//! to avoid linking `bid_binarydecimal.c`. That routine is ported here with
//! its tables (verified byte for byte against the oracle object's .rodata).
//!
//! `Decimal128` is `Bid128 m_value` (`uint64_t w[2]`), trivially copyable:
//! by value it travels in two integer registers and is returned in
//! `rax:rdx`, as `#[repr(C)] Decimal128` does.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod tables;

use core::cmp::Ordering;
use core::mem::MaybeUninit;

use crate::abi::decimal::{Bid128, Decimal128, OptBid32, OptBid64};
use crate::libstdcxx::StdString;
use crate::types::StringData;
use tables::*;

type Flags = u32; // _IDEC_flags

/// `BID_UINT128`, the operand of the BID library. The library relies on its alignment, which
/// `Decimal128` does not have.
#[repr(C, align(16))]
struct BidUint128([u64; 2]);

impl BidUint128 {
    const ZERO: Self = BidUint128([0; 2]);
}

impl From<&Decimal128> for BidUint128 {
    fn from(value: &Decimal128) -> Self {
        BidUint128(value.w)
    }
}

impl From<BidUint128> for Decimal128 {
    fn from(value: BidUint128) -> Self {
        Decimal128 { w: value.0 }
    }
}

// SAFETY: these are the signatures of the C functions. The safe ones only use their arguments,
// for the duration of the call, and accept any value.
unsafe extern "C" {
    safe fn __bid128_add(res: &mut BidUint128, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    safe fn __bid128_sub(res: &mut BidUint128, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    safe fn __bid128_mul(res: &mut BidUint128, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    safe fn __bid128_div(res: &mut BidUint128, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    safe fn __bid128_quantize(res: &mut BidUint128, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    safe fn __bid128_quiet_equal(res: &mut i32, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    safe fn __bid128_quiet_less(res: &mut i32, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    safe fn __bid128_quiet_greater(res: &mut i32, x: &BidUint128, y: &BidUint128, flags: &mut Flags);
    fn __bid128_from_string(res: &mut BidUint128, s: *const u8, flags: &mut Flags);
    fn __bid128_to_string(out: *mut u8, x: &BidUint128, flags: &mut Flags);
    safe fn __bid128_from_uint64(res: &mut BidUint128, x: &u64);
    safe fn __bid128_to_int64_int(res: &mut i64, x: &BidUint128, flags: &mut Flags);
    safe fn __bid128_to_bid32(res: &mut u32, x: &BidUint128, flags: &mut Flags);
    safe fn __bid128_to_bid64(res: &mut u64, x: &BidUint128, flags: &mut Flags);
    safe fn __bid32_to_bid128(res: &mut BidUint128, x: &u32, flags: &mut Flags);
    safe fn __bid64_to_bid128(res: &mut BidUint128, x: &u64, flags: &mut Flags);
    safe fn frexp(x: f64, exp: &mut i32) -> f64;
    fn strtol(s: *const u8, end: *mut *mut u8, base: i32) -> i64;
}

const DECIMAL_EXPONENT_BIAS_128: i32 = 6176;
const DECIMAL_COEFF_HIGH_BITS: u32 = 49;
const DECIMAL_EXP_BITS: u32 = 14;
const DECIMAL_NULL_32: u32 = 0x7c00_00aa;
const DECIMAL_NULL_64: u64 = 0x7c00_0000_0000_00aa;
const MASK_COEFF: u64 = (1u64 << DECIMAL_COEFF_HIGH_BITS) - 1;
const MASK_EXP: u64 = ((1u64 << DECIMAL_EXP_BITS) - 1) << DECIMAL_COEFF_HIGH_BITS;
const MASK_SIGN: u64 = 1u64 << (DECIMAL_COEFF_HIGH_BITS + DECIMAL_EXP_BITS);
const BID_INEXACT_EXCEPTION: u32 = 0x20;
/// Set in the high word of any NaN.
const NAN_BITS: u64 = 0x7c00_0000_0000_0000;
/// Set in the high word of any infinity or NaN.
const INFINITY_BITS: u64 = 0x7800_0000_0000_0000;

#[inline(always)]
fn coefficient_high(d: &Decimal128) -> u64 {
    d.w[1] & MASK_COEFF
}
#[inline(always)]
fn coefficient_low(d: &Decimal128) -> u64 {
    d.w[0]
}

/// `__bid_IDEC_glbround`, the BID library's rounding mode: a `_Thread_local`
/// `unsigned` (always 0, round-to-nearest, as nothing sets it). Read through
/// the initial-exec TLS model; the oracle uses general-dynamic, which the
/// linker relaxes for an executable. Rust has no stable way to name a
/// foreign thread-local, hence the asm.
#[inline(always)]
fn bid_glbround() -> u32 {
    let v: u32;
    // SAFETY: this only reads the variable, which every thread has.
    unsafe {
        core::arch::asm!(
            "mov {p}, qword ptr [rip + __bid_IDEC_glbround@GOTTPOFF]",
            "mov {v:e}, dword ptr fs:[{p}]",
            p = out(reg) _,
            v = out(reg) v,
            options(nostack, readonly, preserves_flags),
        );
    }
    v
}

// --- realm_binary64_to_bid128 ------------------------------------------------
//
// The expanded Intel macros only ever compute exact multi-word products
// (64x64->128, 64x256->320, 256x256->512, 128x256->384) and an exact
// multiply-by-10, with explicit carries. Exact products are unique, so they
// are computed here with u128 limbs. The places where the C++ is *not*
// exact are mirrored as written: `r.w[0] = t_prime.w[4] + 1` (no carry), the
// shift by `e`, and the mod-2^384 multiply by 10.

/// Exact schoolbook product of little-endian words, truncated to `R` words
/// (callers size `R` so nothing is lost, as the C++ macros do).
fn mul_exact<const N: usize, const M: usize, const R: usize>(a: &[u64; N], b: &[u64; M]) -> [u64; R] {
    let mut out = [0u64; R];
    for i in 0..N {
        let mut carry: u128 = 0;
        for j in 0..M {
            if i + j >= R {
                break;
            }
            let t = (a[i] as u128) * (b[j] as u128) + out[i + j] as u128 + carry;
            out[i + j] = t as u64;
            carry = t >> 64;
        }
        if i + M < R {
            out[i + M] = carry as u64;
        }
    }
    out
}

/// `(x << (64 - e)) + (y >> e)` as GCC compiles it for 1 <= e <= 63 (x86
/// masks shift counts, as `wrapping_sh*` does).
#[inline(always)]
fn shrd(lo: u64, hi: u64, e: u32) -> u64 {
    hi.wrapping_shl(64u32.wrapping_sub(e)).wrapping_add(lo.wrapping_shr(e))
}

/// 128-bit right shift by `k` (the `__shr_128_long` macro).
#[inline(always)]
fn shr_128_long(w: &mut [u64; 2], k: i32) {
    if k == 0 {
        return;
    }
    if k >= 64 {
        w[0] = w[1].wrapping_shr((k - 64) as u32);
        w[1] = 0;
    } else {
        w[0] = w[1].wrapping_shl((64 - k) as u32).wrapping_add(w[0].wrapping_shr(k as u32));
        w[1] = w[1].wrapping_shr(k as u32);
    }
}

#[inline(always)]
fn lt_128(ah: u64, al: u64, bh: u64, bl: u64) -> bool {
    ah < bh || (ah == bh && al < bl)
}

#[inline(always)]
fn pack(s: i32, exp: u64, hi: u64, lo: u64) -> Decimal128 {
    Decimal128 { w: [lo, ((s as u64) << 63).wrapping_add(exp << 49).wrapping_add(hi)] }
}

/// `realm_binary64_to_bid128(BID_UINT128* pres, double* px, _IDEC_flags* pfpsf)`.
fn binary64_to_bid128(x: f64, pfpsf: &mut Flags) -> Decimal128 {
    let mut c = [0u64; 2];
    // Unpack the input
    let mut e: i32;
    let mut t: i32;
    c[1] = x.to_bits();
    e = ((c[1] >> 52) & ((1u64 << 11) - 1)) as i32;
    let s = (c[1] >> 63) as i32;
    c[1] &= (1u64 << 52) - 1;
    if e == 0 {
        if c[1] == 0 {
            return pack(s, 6176, 0, 0);
        }
        let l = c[1].leading_zeros() as i32 - (64 - 53);
        c[1] <<= l;
        e = -(l + 1074);
        t = 0;
        *pfpsf |= 0x02;
    } else if e == ((1 << 11) - 1) {
        if c[1] == 0 {
            return pack(s, 0xF << 10, 0, 0);
        }
        if c[1] & (1u64 << 51) == 0 {
            *pfpsf |= 0x01;
        }
        let hi = (c[1] << 13) >> 18;
        let lo = (c[1] << 13) << 46; // (0ull >> 18) + ...
        if 54210108624275u64 < hi || (54210108624275u64 == hi && 4089650035136921599u64 < lo) {
            return pack(s, 0x1F << 9, 0, 0);
        }
        return pack(s, 0x1F << 9, hi, lo);
    } else {
        c[1] += 1u64 << 52;
        t = c[1].trailing_zeros() as i32;
        e -= 1075;
    }

    // Now -1126<=e<=971. Shift up to the top, as a quad coefficient with a
    // shift of 15.
    c[0] = 0;
    c[1] <<= 11;
    t += 113 - 53;
    e -= 113 - 53; // Now e belongs [-1186;911].

    // Exact cases where the exponent is forced to 0 (see the C++ comments).
    if e <= 0 {
        let a = -(e + t);
        let mut cint = c;
        if a <= 0 {
            shr_128_long(&mut cint, 15 - e);
            if lt_128(cint[1], cint[0], 542101086242752, 4003012203950112768) {
                return pack(s, 6176, cint[1], cint[0]);
            }
        } else if a <= 48 {
            let lim = BID_COEFFLIMITS_BID128[a as usize];
            shr_128_long(&mut cint, 15 + t);
            if cint[1] < lim[1] || (cint[1] == lim[1] && cint[0] <= lim[0]) {
                let p5 = BID_POWER_FIVE[a as usize];
                // __mul_128x128_low: the low 128 bits of cint * 5^a.
                let albl = (cint[0] as u128) * (p5[0] as u128);
                let qm64 = p5[0].wrapping_mul(cint[1]).wrapping_add(cint[0].wrapping_mul(p5[1]));
                let lo = albl as u64;
                let hi = qm64.wrapping_add((albl >> 64) as u64);
                return pack(s, (6176 - a) as u64, hi, lo);
            }
        }
    }

    // Estimated (biased) decimal exponent; the provisional exponent is e_out
    // or e_out - 1 depending on the significand check below.
    let e_plus = e + 42152;
    let mut e_out = (((19728 * e_plus) + ((19779 * e_plus) >> 16)) >> 16) - 6512;

    // Bipartite table lookup.
    let mut e_hi = 11232 - e_out;
    let e_lo = e_hi & 127;
    e_hi >>= 7;

    let mut r: [u64; 4] = BID_INNERTABLE_SIG[e_lo as usize];
    let mut f = BID_INNERTABLE_EXP[e_lo as usize];
    if e_hi != 39 {
        let s_prime = BID_OUTERTABLE_SIG[e_hi as usize];
        f = f + 256 + BID_OUTERTABLE_EXP[e_hi as usize];
        let t_prime: [u64; 8] = mul_exact(&r, &s_prime);
        // No carry out of the increment, as in the C++.
        r = [t_prime[4].wrapping_add(1), t_prime[5], t_prime[6], t_prime[7]];
    }

    // z = c * r (128 x 256 -> 384).
    let mut z: [u64; 6] = mul_exact(&c, &r);

    // Adjustive shift, ignoring the lower 128 bits.
    let e = (-(241 + e + f)) as u32;
    z[0] = shrd(z[0], z[1], e);
    z[1] = shrd(z[1], z[2], e);
    z[2] = shrd(z[2], z[3], e);
    z[3] = shrd(z[3], z[4], e);
    z[4] = shrd(z[4], z[5], e);
    z[5] = z[5].wrapping_shr(e);

    // Test against 10^33 and adjust: z *= 10 (mod 2^384, the top carry is
    // dropped as in the C++).
    if lt_128(z[5], z[4], 54210108624275, 4089650035136921600) {
        let mut carry: u128 = 0;
        for w in z.iter_mut() {
            let v = (*w as u128) * 10 + carry;
            *w = v as u64;
            carry = v >> 64;
        }
        e_out -= 1;
    }

    // Provisional results, rounded with the round-sticky words.
    let mut c_prov_hi = z[5];
    let mut c_prov_lo = z[4];
    let ix = ((bid_glbround() << 2) as usize) + (((s & 1) << 1) as usize) + (c_prov_lo & 1) as usize;
    let rb = BID_ROUNDBOUND_128[ix];
    if rb[1] < z[3] || (rb[1] == z[3] && rb[0] < z[2]) {
        c_prov_lo = c_prov_lo.wrapping_add(1);
        if c_prov_lo == 0 {
            c_prov_hi = c_prov_hi.wrapping_add(1);
        } else if c_prov_lo == 4003012203950112768 && c_prov_hi == 542101086242752 {
            c_prov_hi = 54210108624275;
            c_prov_lo = 4089650035136921600;
            e_out += 1;
        }
    }

    // Inexact flag.
    if z[3] != 0 || z[2] != 0 {
        *pfpsf |= 0x20;
    }
    pack(s, e_out as u64, c_prov_hi, c_prov_lo)
}

/// `bid_roundbound_128`: by rounding mode, sign and parity (see the C++).
static BID_ROUNDBOUND_128: [[u64; 2]; 20] = {
    const HALF: [u64; 2] = [0, 1 << 63];
    const HALF_M1: [u64; 2] = [!0, (1 << 63) - 1];
    const ALL: [u64; 2] = [!0, !0];
    const NONE: [u64; 2] = [0, 0];
    [
        HALF, HALF_M1, HALF, HALF_M1, // to nearest
        ALL, ALL, NONE, NONE, // down
        NONE, NONE, ALL, ALL, // up
        ALL, ALL, ALL, ALL, // to zero
        HALF_M1, HALF_M1, HALF_M1, HALF_M1, // ties away
    ]
};

// --- the BID library ------------------------------------------------------------

type BinaryOp = extern "C" fn(&mut BidUint128, &BidUint128, &BidUint128, &mut Flags);

/// The result of an operation whose flags are not used.
fn binary(op: BinaryOp, x: &Decimal128, y: &Decimal128) -> Decimal128 {
    let mut res = BidUint128::ZERO;
    op(&mut res, &x.into(), &y.into(), &mut 0);
    res.into()
}

type Comparison = extern "C" fn(&mut i32, &BidUint128, &BidUint128, &mut Flags);

fn compares(op: Comparison, x: &Decimal128, y: &Decimal128) -> bool {
    let mut res = 0;
    op(&mut res, &x.into(), &y.into(), &mut 0);
    res != 0
}

// --- values -----------------------------------------------------------------------

impl Decimal128 {
    /// `Decimal128()`, which is `Decimal128(0)`.
    pub fn new() -> Self {
        Self::from_int(0)
    }

    /// `Decimal128(null)`.
    pub const fn null() -> Self {
        Decimal128 { w: [0xaa, NAN_BITS] }
    }

    /// `Decimal128(int)`.
    pub fn from_int(val: i32) -> Self {
        Self::from_i64(val.into())
    }

    /// `Decimal128(int64_t)`: sign and magnitude, exponent 0. `INT64_MIN` keeps its bit
    /// pattern, which is its magnitude.
    pub fn from_i64(val: i64) -> Self {
        let sign = if val < 0 { MASK_SIGN } else { 0 };
        Decimal128 { w: [val.unsigned_abs(), sign | (DECIMAL_EXPONENT_BIAS_128 as u64) << DECIMAL_COEFF_HIGH_BITS] }
    }

    /// `Decimal128(uint64_t)`.
    pub fn from_u64(val: u64) -> Self {
        let mut res = BidUint128::ZERO;
        __bid128_from_uint64(&mut res, &val);
        res.into()
    }

    /// `Decimal128(double, RoundTo)` (ported from MongoDB's Decimal128): converts, then
    /// quantizes to 7 or 15 significant digits, unless the value already has few enough
    /// or is infinite or NaN.
    pub fn from_f64(val: f64, digits7: bool) -> Self {
        let (digits, largest_coeff) = if digits7 { (7, 9_999_999) } else { (15, 999_999_999_999_999) };
        let converted = binary64_to_bid128(val, &mut 0);
        if (coefficient_low(&converted) <= largest_coeff && coefficient_high(&converted) == 0) || !val.is_finite() {
            return converted;
        }

        // The base-2 exponent of val (frexp normalizes to [0.5, 1)).
        let mut base2_exp = 0;
        frexp(val, &mut base2_exp);
        base2_exp -= 1;

        // Lower bound of the base-10 exponent; integer division truncates.
        let mut base10_exp = (base2_exp * 30103) / (100 * 1000);
        if base2_exp < 0 {
            base10_exp -= 1;
        }
        let quantize = |exponent: i32| {
            let biased = i64::from(exponent + DECIMAL_EXPONENT_BIAS_128) as u64;
            binary(__bid128_quantize, &converted, &Decimal128 { w: [1, biased << DECIMAL_COEFF_HIGH_BITS] })
        };
        let quantized = quantize(base10_exp - (digits - 1));
        // If that gives too many digits, the exponent was one too low.
        if coefficient_low(&quantized) > largest_coeff {
            return quantize(base10_exp - (digits - 2));
        }
        quantized
    }

    /// `Decimal128(Bid32)`: the 32-bit null maps to the 128-bit null.
    pub fn from_bid32(val: u32) -> Self {
        if val == DECIMAL_NULL_32 {
            return Self::null();
        }
        let mut res = BidUint128::ZERO;
        __bid32_to_bid128(&mut res, &val, &mut 0);
        res.into()
    }

    /// `Decimal128(Bid64)`: the 64-bit null maps to the 128-bit null.
    pub fn from_bid64(val: u64) -> Self {
        if val == DECIMAL_NULL_64 {
            return Self::null();
        }
        let mut res = BidUint128::ZERO;
        __bid64_to_bid128(&mut res, &val, &mut 0);
        res.into()
    }

    /// The number that is the text at `text`.
    ///
    /// # Safety
    /// `text` must be a C string.
    pub unsafe fn from_c_str(text: *const u8) -> Self {
        let mut res = BidUint128::ZERO;
        // SAFETY: same contract.
        unsafe { __bid128_from_string(&mut res, text, &mut 0) };
        res.into()
    }

    pub fn is_null(&self) -> bool {
        *self == Self::null()
    }

    /// Also true for null.
    pub fn is_nan(&self) -> bool {
        self.w[1] & NAN_BITS == NAN_BITS
    }

    /// The coefficient, the exponent and whether the sign is negative.
    pub fn unpack(&self) -> (Bid128, i32, bool) {
        let exponent = ((self.w[1] & MASK_EXP) >> DECIMAL_COEFF_HIGH_BITS) as i32 - DECIMAL_EXPONENT_BIAS_128;
        let coefficient = Decimal128 { w: [coefficient_low(self), coefficient_high(self)] };
        (coefficient, exponent, self.w[1] & MASK_SIGN != 0)
    }

    /// `to_int`: the integer part, if the conversion raises no flag.
    pub fn to_int(&self) -> Option<i64> {
        let (mut res, mut flags) = (0, 0);
        __bid128_to_int64_int(&mut res, &self.into(), &mut flags);
        (flags == 0).then_some(res)
    }

    /// `to_bid32`: `None` if the conversion raises a flag other than "inexact".
    pub fn to_bid32(&self) -> Option<u32> {
        if self.is_null() {
            return Some(DECIMAL_NULL_32);
        }
        let (mut res, mut flags) = (0, 0);
        __bid128_to_bid32(&mut res, &self.into(), &mut flags);
        (flags & !BID_INEXACT_EXCEPTION == 0).then_some(res)
    }

    /// `to_bid64`, as `to_bid32`.
    pub fn to_bid64(&self) -> Option<u64> {
        if self.is_null() {
            return Some(DECIMAL_NULL_64);
        }
        let (mut res, mut flags) = (0, 0);
        __bid128_to_bid64(&mut res, &self.into(), &mut flags);
        (flags & !BID_INEXACT_EXCEPTION == 0).then_some(res)
    }

    /// `operator==`: the numbers are equal, or both are NaNs with the same bits. The `==` of
    /// Rust compares the bits of any value.
    pub fn cxx_eq(&self, rhs: &Self) -> bool {
        compares(__bid128_quiet_equal, self, rhs) || (self.is_nan() && self == rhs)
    }

    /// `compare`: NaNs are first, and ordered by their bits.
    pub fn cxx_cmp(&self, rhs: &Self) -> Ordering {
        if compares(__bid128_quiet_less, self, rhs) {
            return Ordering::Less;
        }
        if compares(__bid128_quiet_greater, self, rhs) {
            return Ordering::Greater;
        }
        match (self.is_nan(), rhs.is_nan()) {
            (false, false) => Ordering::Equal,
            (true, true) => (self.w[1], self.w[0]).cmp(&(rhs.w[1], rhs.w[0])),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
        }
    }

    /// The text of `to_string`. If the coefficient needs its high word, the BID library writes
    /// it. Otherwise the digits get a decimal point and an exponent as needed.
    ///
    /// The C++ makes several `std::string`s for it. They are not reproduced, because the text
    /// is only for query descriptions and logs, never before a file is written.
    pub(crate) fn to_text(self) -> String {
        if self.is_null() {
            return "NULL".into();
        }
        let (coefficient, mut exponent, negative) = self.unpack();
        if coefficient.w[1] != 0 {
            let mut buffer = [0u8; 64];
            // SAFETY: the C++ has a buffer of this size too.
            unsafe { __bid128_to_string(buffer.as_mut_ptr(), &(&self).into(), &mut 0) };
            return buffer.iter().take_while(|c| **c != 0).map(|c| char::from(*c)).collect();
        }
        let sign = if negative { "-" } else { "" };
        if self.w[1] & INFINITY_BITS == INFINITY_BITS {
            return format!("{sign}{}", if self.is_nan() { "NaN" } else { "Inf" });
        }
        let digits = coefficient.w[0].to_string();
        let mut digits_before = digits.len();
        while digits_before > 1 && exponent != 0 {
            digits_before -= 1;
            exponent += 1;
        }
        let (before, after) = digits.split_at(digits_before);
        let point = if after.is_empty() { "" } else { "." };
        let exponent = if exponent == 0 { String::new() } else { format!("E{exponent}") };
        format!("{sign}{before}{point}{after}{exponent}")
    }
}

impl Default for Decimal128 {
    fn default() -> Self {
        Self::new()
    }
}

// --- constructors -------------------------------------------------------------

/// The complete-object and base-object constructors, which are the same.
macro_rules! constructor {
    ($(#[$doc:meta])* $c1:literal, $c2:literal, $name:ident($($arg:ident: $ty:ty),*) $value:expr) => {
        $(#[$doc])*
        #[export_name = $c1]
        pub extern "C" fn $name(this: &mut MaybeUninit<Decimal128>, $($arg: $ty),*) {
            this.write($value);
        }

        const _: () = {
            #[export_name = $c2]
            extern "C" fn base_object(this: &mut MaybeUninit<Decimal128>, $($arg: $ty),*) {
                $name(this, $($arg),*)
            }
        };
    };
}

constructor! {
    /// `Decimal128() noexcept`.
    "_ZN5realm10Decimal128C1Ev", "_ZN5realm10Decimal128C2Ev",
    ctor_default() Decimal128::new()
}
constructor! {
    /// `Decimal128(double, RoundTo) noexcept`. `RoundTo::Digits7` is 0.
    "_ZN5realm10Decimal128C1EdNS0_7RoundToE", "_ZN5realm10Decimal128C2EdNS0_7RoundToE",
    ctor_double(val: f64, rounding_precision: i32) Decimal128::from_f64(val, rounding_precision == 0)
}
constructor! {
    /// `Decimal128(int) noexcept`.
    "_ZN5realm10Decimal128C1Ei", "_ZN5realm10Decimal128C2Ei",
    ctor_int(val: i32) Decimal128::from_int(val)
}
constructor! {
    /// `Decimal128(int64_t) noexcept`.
    "_ZN5realm10Decimal128C1El", "_ZN5realm10Decimal128C2El",
    ctor_i64(val: i64) Decimal128::from_i64(val)
}
constructor! {
    /// `Decimal128(uint64_t) noexcept`.
    "_ZN5realm10Decimal128C1Em", "_ZN5realm10Decimal128C2Em",
    ctor_u64(val: u64) Decimal128::from_u64(val)
}
constructor! {
    /// `Decimal128(Bid32) noexcept`.
    "_ZN5realm10Decimal128C1ENS0_5Bid32E", "_ZN5realm10Decimal128C2ENS0_5Bid32E",
    ctor_bid32(val: u32) Decimal128::from_bid32(val)
}
constructor! {
    /// `Decimal128(Bid64) noexcept`.
    "_ZN5realm10Decimal128C1ENS0_5Bid64E", "_ZN5realm10Decimal128C2ENS0_5Bid64E",
    ctor_bid64(val: u64) Decimal128::from_bid64(val)
}
constructor! {
    /// `Decimal128(Bid128 coefficient, int exponent, bool sign) noexcept`. The exponent is
    /// sign-extended, so a biased exponent below 0 sets the sign too.
    "_ZN5realm10Decimal128C1ENS0_6Bid128Eib", "_ZN5realm10Decimal128C2ENS0_6Bid128Eib",
    ctor_parts(coefficient: Bid128, exponent: i32, sign: i32) {
        let sign = if sign as u8 != 0 { MASK_SIGN } else { 0 };
        let exponent = i64::from(exponent.wrapping_add(DECIMAL_EXPONENT_BIAS_128)) as u64;
        Decimal128 { w: [coefficient.w[0], coefficient.w[1] | sign | (exponent << DECIMAL_COEFF_HIGH_BITS)] }
    }
}
constructor! {
    /// `Decimal128(null) noexcept`. The empty `realm::null` argument takes no register.
    "_ZN5realm10Decimal128C1ENS_4nullE", "_ZN5realm10Decimal128C2ENS_4nullE",
    ctor_null() Decimal128::null()
}

/// `Decimal128(StringData) noexcept`.
///
/// # Safety
/// `init` must be a C string: its size is not used.
#[export_name = "_ZN5realm10Decimal128C1ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_string(this: &mut MaybeUninit<Decimal128>, init: StringData) {
    // SAFETY: same contract.
    this.write(unsafe { Decimal128::from_c_str(init.data) });
}

/// Base-object constructor: identical.
///
/// # Safety
/// As for [`ctor_string`].
#[export_name = "_ZN5realm10Decimal128C2ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_string_c2(this: &mut MaybeUninit<Decimal128>, init: StringData) {
    // SAFETY: same contract.
    unsafe { ctor_string(this, init) }
}

/// `static Decimal128 nan(const char* init) noexcept`: a quiet NaN whose payload is
/// `strtol(init, nullptr, 10)`.
///
/// # Safety
/// `init` must be a C string.
#[export_name = "_ZN5realm10Decimal1283nanEPKc"]
pub unsafe extern "C" fn nan(init: *const u8) -> Decimal128 {
    // SAFETY: same contract.
    Decimal128 { w: [unsafe { strtol(init, core::ptr::null_mut(), 10) } as u64, NAN_BITS] }
}

// --- queries ------------------------------------------------------------------

#[export_name = "_ZNK5realm10Decimal1287is_nullEv"]
pub extern "C" fn is_null(this: &Decimal128) -> bool {
    this.is_null()
}

#[export_name = "_ZNK5realm10Decimal1286is_nanEv"]
pub extern "C" fn is_nan(this: &Decimal128) -> bool {
    this.is_nan()
}

/// `bool to_int(int64_t&) const noexcept`.
#[export_name = "_ZNK5realm10Decimal1286to_intERl"]
pub extern "C" fn to_int(this: &Decimal128, i: &mut MaybeUninit<i64>) -> bool {
    this.to_int().map(|res| i.write(res)).is_some()
}

#[export_name = "_ZNK5realm10Decimal128eqERKS0_"]
pub extern "C" fn eq(this: &Decimal128, rhs: &Decimal128) -> bool {
    this.cxx_eq(rhs)
}

#[export_name = "_ZNK5realm10Decimal128neERKS0_"]
pub extern "C" fn ne(this: &Decimal128, rhs: &Decimal128) -> bool {
    !this.cxx_eq(rhs)
}

/// `int compare(const Decimal128&) const noexcept`.
#[export_name = "_ZNK5realm10Decimal1287compareERKS0_"]
pub extern "C" fn compare(this: &Decimal128, rhs: &Decimal128) -> i32 {
    this.cxx_cmp(rhs) as i32
}

#[export_name = "_ZNK5realm10Decimal128ltERKS0_"]
pub extern "C" fn lt(this: &Decimal128, rhs: &Decimal128) -> bool {
    this.cxx_cmp(rhs).is_lt()
}

#[export_name = "_ZNK5realm10Decimal128gtERKS0_"]
pub extern "C" fn gt(this: &Decimal128, rhs: &Decimal128) -> bool {
    this.cxx_cmp(rhs).is_gt()
}

#[export_name = "_ZNK5realm10Decimal128leERKS0_"]
pub extern "C" fn le(this: &Decimal128, rhs: &Decimal128) -> bool {
    this.cxx_cmp(rhs).is_le()
}

#[export_name = "_ZNK5realm10Decimal128geERKS0_"]
pub extern "C" fn ge(this: &Decimal128, rhs: &Decimal128) -> bool {
    this.cxx_cmp(rhs).is_ge()
}

// --- arithmetic ---------------------------------------------------------------

#[export_name = "_ZNK5realm10Decimal128mlEl"]
pub extern "C" fn mul_i64(this: &Decimal128, mul: i64) -> Decimal128 {
    mul_dec(this, Decimal128::from_i64(mul))
}

#[export_name = "_ZNK5realm10Decimal128mlEm"]
pub extern "C" fn mul_usize(this: &Decimal128, mul: usize) -> Decimal128 {
    mul_dec(this, Decimal128::from_u64(mul as u64))
}

#[export_name = "_ZNK5realm10Decimal128mlEi"]
pub extern "C" fn mul_int(this: &Decimal128, mul: i32) -> Decimal128 {
    mul_dec(this, Decimal128::from_int(mul))
}

#[export_name = "_ZNK5realm10Decimal128mlES0_"]
pub extern "C" fn mul_dec(this: &Decimal128, mul: Decimal128) -> Decimal128 {
    binary(__bid128_mul, this, &mul)
}

#[export_name = "_ZNK5realm10Decimal128dvEl"]
pub extern "C" fn div_i64(this: &Decimal128, div: i64) -> Decimal128 {
    div_dec(this, Decimal128::from_i64(div))
}

#[export_name = "_ZNK5realm10Decimal128dvEm"]
pub extern "C" fn div_usize(this: &Decimal128, div: usize) -> Decimal128 {
    div_dec(this, Decimal128::from_u64(div as u64))
}

#[export_name = "_ZNK5realm10Decimal128dvEi"]
pub extern "C" fn div_int(this: &Decimal128, div: i32) -> Decimal128 {
    div_dec(this, Decimal128::from_int(div))
}

#[export_name = "_ZNK5realm10Decimal128dvES0_"]
pub extern "C" fn div_dec(this: &Decimal128, div: Decimal128) -> Decimal128 {
    binary(__bid128_div, this, &div)
}

#[export_name = "_ZN5realm10Decimal128pLES0_"]
pub extern "C" fn add_assign(this: &mut Decimal128, rhs: Decimal128) -> &mut Decimal128 {
    *this = binary(__bid128_add, this, &rhs);
    this
}

#[export_name = "_ZN5realm10Decimal128mIES0_"]
pub extern "C" fn sub_assign(this: &mut Decimal128, rhs: Decimal128) -> &mut Decimal128 {
    *this = binary(__bid128_sub, this, &rhs);
    this
}

// --- strings ------------------------------------------------------------------

/// `static bool is_valid_str(StringData) noexcept`: parses to something other than NaN.
///
/// # Safety
/// As for [`ctor_string`].
#[export_name = "_ZN5realm10Decimal12812is_valid_strENS_10StringDataE"]
pub unsafe extern "C" fn is_valid_str(str: StringData) -> bool {
    // SAFETY: same contract.
    !unsafe { Decimal128::from_c_str(str.data) }.is_nan()
}

/// `std::string to_string() const noexcept`.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZNK5realm10Decimal1289to_stringB5cxx11Ev"]
pub unsafe extern "C" fn to_string(ret: *mut u8, this: &Decimal128) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret.cast(), this.to_text().as_bytes()) };
    ret
}

// --- narrowing and unpacking --------------------------------------------------

/// `std::optional<Bid32> to_bid32() const noexcept`. The payload of an empty optional is
/// indeterminate in the C++; it is 0 here.
#[export_name = "_ZNK5realm10Decimal1288to_bid32Ev"]
pub extern "C" fn to_bid32(this: &Decimal128) -> OptBid32 {
    let res = this.to_bid32();
    OptBid32 { u: res.unwrap_or(0), engaged: res.is_some() }
}

/// `std::optional<Bid64> to_bid64() const noexcept`, as `to_bid32`.
#[export_name = "_ZNK5realm10Decimal1288to_bid64Ev"]
pub extern "C" fn to_bid64(this: &Decimal128) -> OptBid64 {
    let res = this.to_bid64();
    OptBid64 { w: res.unwrap_or(0), engaged: res.is_some() }
}

/// `void unpack(Bid128& coefficient, int& exponent, bool& sign) const noexcept`.
#[export_name = "_ZNK5realm10Decimal1286unpackERNS0_6Bid128ERiRb"]
pub extern "C" fn unpack(
    this: &Decimal128,
    coefficient: &mut MaybeUninit<Bid128>,
    exponent: &mut MaybeUninit<i32>,
    sign: &mut MaybeUninit<bool>,
) {
    let parts = this.unpack();
    coefficient.write(parts.0);
    exponent.write(parts.1);
    sign.write(parts.2);
}

/// `bool operator==(Decimal128::Bid32, Decimal128::Bid32) noexcept`: equal
/// bits, both zero, or the same value at different exponents (scaling the
/// one with the larger exponent by at most 10^6).
#[export_name = "_ZN5realmeqENS_10Decimal1285Bid32ES1_"]
pub extern "C" fn bid32_eq(lhs: u32, rhs: u32) -> bool {
    const DECIMAL_COEFF_BITS_32: u32 = 23;
    const DECIMAL_EXP_BITS_32: u32 = 8;
    const MASK_COEFF_32: u32 = (1 << DECIMAL_COEFF_BITS_32) - 1;
    const MASK_EXP_32: u32 = ((1 << DECIMAL_EXP_BITS_32) - 1) << DECIMAL_COEFF_BITS_32;
    const MASK_SIGN_32: u32 = 1 << (DECIMAL_COEFF_BITS_32 + DECIMAL_EXP_BITS_32);

    let (x, y) = (lhs, rhs);
    if x == y {
        return true;
    }
    let mut sig_x = x & MASK_COEFF_32;
    let mut sig_y = y & MASK_COEFF_32;
    let x_is_zero = sig_x == 0;
    let y_is_zero = sig_y == 0;
    if x_is_zero && y_is_zero {
        return true;
    } else if x_is_zero != y_is_zero {
        return false;
    }
    if (x ^ y) & MASK_SIGN_32 != 0 {
        return false;
    }
    let mut exp_x = ((x & MASK_EXP_32) >> DECIMAL_COEFF_BITS_32) as i32;
    let mut exp_y = ((y & MASK_EXP_32) >> DECIMAL_COEFF_BITS_32) as i32;
    // Make exp_y the bigger one
    if exp_x > exp_y {
        core::mem::swap(&mut exp_x, &mut exp_y);
        core::mem::swap(&mut sig_x, &mut sig_y);
    }
    if exp_y - exp_x > 6 {
        return false;
    }
    for _ in 0..(exp_y - exp_x) {
        sig_y *= 10;
        if sig_y > 9999999 {
            return false;
        }
    }
    sig_y == sig_x
}
