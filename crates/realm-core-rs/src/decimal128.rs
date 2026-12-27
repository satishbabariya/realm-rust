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

mod tables;

use crate::abi::decimal::{Bid128, Decimal128, OptBid32, OptBid64};
use crate::string_data::StringData;
use tables::*;

type Flags = u32; // _IDEC_flags

extern "C" {
    fn __bid128_add(res: *mut Bid128, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_sub(res: *mut Bid128, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_mul(res: *mut Bid128, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_div(res: *mut Bid128, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_quantize(res: *mut Bid128, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_quiet_equal(res: *mut i32, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_quiet_less(res: *mut i32, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_quiet_greater(res: *mut i32, x: *const Bid128, y: *const Bid128, flags: *mut Flags);
    fn __bid128_from_string(res: *mut Bid128, s: *const u8, flags: *mut Flags);
    fn __bid128_to_string(out: *mut u8, x: *const Bid128, flags: *mut Flags);
    fn __bid128_from_uint64(res: *mut Bid128, x: *const u64);
    fn __bid128_to_int64_int(res: *mut i64, x: *const Bid128, flags: *mut Flags);
    fn __bid128_to_bid32(res: *mut u32, x: *const Bid128, flags: *mut Flags);
    fn __bid128_to_bid64(res: *mut u64, x: *const Bid128, flags: *mut Flags);
    fn __bid32_to_bid128(res: *mut Bid128, x: *const u32, flags: *mut Flags);
    fn __bid64_to_bid128(res: *mut Bid128, x: *const u64, flags: *mut Flags);
    fn frexp(x: f64, exp: *mut i32) -> f64;
    fn strtol(s: *const u8, end: *mut *mut u8, base: i32) -> i64;
    fn strlen(s: *const u8) -> usize;
}

const DECIMAL_EXPONENT_BIAS_128: i32 = 6176;
const DECIMAL_COEFF_HIGH_BITS: u32 = 49;
const DECIMAL_EXP_BITS: u32 = 14;
const DECIMAL_NULL_32: u32 = 0x7c00_00aa;
const DECIMAL_NULL_64: u64 = 0x7c00_0000_0000_00aa;
const DECIMAL_NULL_128: Decimal128 = Decimal128 { w: [0xaa, 0x7c00_0000_0000_0000] };
const MASK_COEFF: u64 = (1u64 << DECIMAL_COEFF_HIGH_BITS) - 1;
const MASK_EXP: u64 = ((1u64 << DECIMAL_EXP_BITS) - 1) << DECIMAL_COEFF_HIGH_BITS;
const MASK_SIGN: u64 = 1u64 << (DECIMAL_COEFF_HIGH_BITS + DECIMAL_EXP_BITS);
const BID_INEXACT_EXCEPTION: u32 = 0x20;

const D0: Decimal128 = Decimal128 { w: [0, 0] };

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
    let s: i32;
    let mut t: i32;
    c[1] = x.to_bits();
    e = ((c[1] >> 52) & ((1u64 << 11) - 1)) as i32;
    s = (c[1] >> 63) as i32;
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

// --- constructors -------------------------------------------------------------

/// `Decimal128() noexcept : Decimal128(0)`.
#[export_name = "_ZN5realm10Decimal128C2Ev"]
pub unsafe extern "C" fn ctor_default(this: *mut Decimal128) {
    ctor_int(this, 0)
}
#[export_name = "_ZN5realm10Decimal128C1Ev"]
pub unsafe extern "C" fn ctor_default_c1(this: *mut Decimal128) {
    ctor_default(this)
}

/// `Decimal128(double, RoundTo) noexcept` (ported from MongoDB's Decimal128):
/// convert, then, unless the value already has few enough digits or is
/// infinite or NaN, quantize to 7 or 15 significant digits.
#[export_name = "_ZN5realm10Decimal128C2EdNS0_7RoundToE"]
pub unsafe extern "C" fn ctor_double(this: *mut Decimal128, val: f64, rounding_precision: i32) {
    let digits7 = rounding_precision == 0; // RoundTo::Digits7
    let largest_coeff: u64 = if digits7 { 9999999 } else { 999999999999999 };
    let mut flags: Flags = 0;
    let converted_value = binary64_to_bid128(val, &mut flags);
    *this = converted_value;

    if (coefficient_low(&*this) <= largest_coeff && coefficient_high(&*this) == 0)
        || val.is_infinite()
        || val.is_nan()
    {
        return;
    }

    // The base-2 exponent of val (frexp normalizes to [0.5, 1)).
    let mut base2_exp: i32 = 0;
    frexp(val, &mut base2_exp);
    base2_exp -= 1;

    // Lower bound of the base-10 exponent; integer division truncates.
    let mut base10_exp = (base2_exp * 30103) / (100 * 1000);
    if base2_exp < 0 {
        base10_exp -= 1;
    }

    let mut adjust: i32 = if digits7 { 6 } else { 14 };
    let q = Decimal128 {
        w: [1, ((base10_exp - adjust + DECIMAL_EXPONENT_BIAS_128) as i64 as u64) << DECIMAL_COEFF_HIGH_BITS],
    };
    let mut quantized = D0;
    __bid128_quantize(&mut quantized, &converted_value, &q, &mut flags);
    *this = quantized;

    // If that did not give exactly 15 (or 7) digits, the exponent guess was
    // one off: quantize once more with base10Exp + 1. The C++ computes this
    // exponent in uint64_t arithmetic; mirrored.
    if coefficient_low(&*this) > largest_coeff {
        adjust -= 1;
        let e = (base10_exp as i64 as u64)
            .wrapping_sub(adjust as i64 as u64)
            .wrapping_add(DECIMAL_EXPONENT_BIAS_128 as u64);
        let q1 = Decimal128 { w: [1, e << DECIMAL_COEFF_HIGH_BITS] };
        __bid128_quantize(&mut quantized, &converted_value, &q1, &mut flags);
        *this = quantized;
    }
}
#[export_name = "_ZN5realm10Decimal128C1EdNS0_7RoundToE"]
pub unsafe extern "C" fn ctor_double_c1(this: *mut Decimal128, val: f64, rounding_precision: i32) {
    ctor_double(this, val, rounding_precision)
}

/// `Decimal128(int) noexcept : Decimal128(int64_t(val))`.
#[export_name = "_ZN5realm10Decimal128C2Ei"]
pub unsafe extern "C" fn ctor_int(this: *mut Decimal128, val: i32) {
    ctor_i64(this, val as i64)
}
#[export_name = "_ZN5realm10Decimal128C1Ei"]
pub unsafe extern "C" fn ctor_int_c1(this: *mut Decimal128, val: i32) {
    ctor_int(this, val)
}

/// `Decimal128(int64_t) noexcept`: sign and magnitude, exponent 0.
/// `INT64_MIN` keeps its bit pattern, which is its magnitude.
#[export_name = "_ZN5realm10Decimal128C2El"]
pub unsafe extern "C" fn ctor_i64(this: *mut Decimal128, val: i64) {
    let expon = (DECIMAL_EXPONENT_BIAS_128 as u64) << DECIMAL_COEFF_HIGH_BITS;
    if val < 0 {
        (*this).w[1] = expon | MASK_SIGN;
        (*this).w[0] = if val == i64::MIN { val as u64 } else { (!(val as u64)).wrapping_add(1) };
    } else {
        (*this).w[1] = expon;
        (*this).w[0] = val as u64;
    }
}
#[export_name = "_ZN5realm10Decimal128C1El"]
pub unsafe extern "C" fn ctor_i64_c1(this: *mut Decimal128, val: i64) {
    ctor_i64(this, val)
}

/// `Decimal128(uint64_t) noexcept`: `bid128_from_uint64`.
#[export_name = "_ZN5realm10Decimal128C2Em"]
pub unsafe extern "C" fn ctor_u64(this: *mut Decimal128, val: u64) {
    let mut expanded = D0;
    __bid128_from_uint64(&mut expanded, &val);
    *this = expanded;
}
#[export_name = "_ZN5realm10Decimal128C1Em"]
pub unsafe extern "C" fn ctor_u64_c1(this: *mut Decimal128, val: u64) {
    ctor_u64(this, val)
}

/// `Decimal128(Bid32) noexcept`: the 32-bit null maps to the 128-bit null.
#[export_name = "_ZN5realm10Decimal128C2ENS0_5Bid32E"]
pub unsafe extern "C" fn ctor_bid32(this: *mut Decimal128, val: u32) {
    if val == DECIMAL_NULL_32 {
        *this = DECIMAL_NULL_128;
        return;
    }
    let mut flags: Flags = 0;
    let mut tmp = D0;
    __bid32_to_bid128(&mut tmp, &val, &mut flags);
    *this = tmp;
}
#[export_name = "_ZN5realm10Decimal128C1ENS0_5Bid32E"]
pub unsafe extern "C" fn ctor_bid32_c1(this: *mut Decimal128, val: u32) {
    ctor_bid32(this, val)
}

/// `Decimal128(Bid64) noexcept`: the 64-bit null maps to the 128-bit null.
#[export_name = "_ZN5realm10Decimal128C2ENS0_5Bid64E"]
pub unsafe extern "C" fn ctor_bid64(this: *mut Decimal128, val: u64) {
    if val == DECIMAL_NULL_64 {
        *this = DECIMAL_NULL_128;
        return;
    }
    let mut flags: Flags = 0;
    let mut tmp = D0;
    __bid64_to_bid128(&mut tmp, &val, &mut flags);
    *this = tmp;
}
#[export_name = "_ZN5realm10Decimal128C1ENS0_5Bid64E"]
pub unsafe extern "C" fn ctor_bid64_c1(this: *mut Decimal128, val: u64) {
    ctor_bid64(this, val)
}

/// `Decimal128(Bid128 coefficient, int exponent, bool sign) noexcept`.
/// The exponent is widened through `uint64_t`, as in the C++.
#[export_name = "_ZN5realm10Decimal128C2ENS0_6Bid128Eib"]
pub unsafe extern "C" fn ctor_parts(this: *mut Decimal128, coefficient: Bid128, exponent: i32, sign: i32) {
    let sign = sign as u8 != 0; // bool arrives in the low byte
    let sign_x = if sign { MASK_SIGN } else { 0 };
    *this = coefficient;
    let tmp = (exponent.wrapping_add(DECIMAL_EXPONENT_BIAS_128)) as i64 as u64;
    (*this).w[1] |= sign_x | (tmp << DECIMAL_COEFF_HIGH_BITS);
}
#[export_name = "_ZN5realm10Decimal128C1ENS0_6Bid128Eib"]
pub unsafe extern "C" fn ctor_parts_c1(this: *mut Decimal128, coefficient: Bid128, exponent: i32, sign: i32) {
    ctor_parts(this, coefficient, exponent, sign)
}

/// `Decimal128(StringData) noexcept`: `bid128_from_string` on the data
/// pointer (the string must be NUL-terminated, as for the C++).
#[export_name = "_ZN5realm10Decimal128C2ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_string(this: *mut Decimal128, init: StringData) {
    let mut flags: Flags = 0;
    let mut tmp = D0;
    __bid128_from_string(&mut tmp, init.data, &mut flags);
    *this = tmp;
}
#[export_name = "_ZN5realm10Decimal128C1ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_string_c1(this: *mut Decimal128, init: StringData) {
    ctor_string(this, init)
}

/// `Decimal128(null) noexcept`. The empty `realm::null` argument takes no
/// register.
#[export_name = "_ZN5realm10Decimal128C2ENS_4nullE"]
pub unsafe extern "C" fn ctor_null(this: *mut Decimal128) {
    (*this).w[0] = 0xaa;
    (*this).w[1] = 0x7c00_0000_0000_0000;
}
#[export_name = "_ZN5realm10Decimal128C1ENS_4nullE"]
pub unsafe extern "C" fn ctor_null_c1(this: *mut Decimal128) {
    ctor_null(this)
}

/// `static Decimal128 nan(const char* init) noexcept`: a quiet NaN whose
/// payload is `strtol(init, nullptr, 10)`.
#[export_name = "_ZN5realm10Decimal1283nanEPKc"]
pub unsafe extern "C" fn nan(init: *const u8) -> Decimal128 {
    Decimal128 { w: [strtol(init, core::ptr::null_mut(), 10) as u64, 0x7c00_0000_0000_0000] }
}

// --- queries ------------------------------------------------------------------

#[export_name = "_ZNK5realm10Decimal1287is_nullEv"]
pub unsafe extern "C" fn is_null(this: *const Decimal128) -> bool {
    (*this).w[0] == 0xaa && (*this).w[1] == 0x7c00_0000_0000_0000
}

#[export_name = "_ZNK5realm10Decimal1286is_nanEv"]
pub unsafe extern "C" fn is_nan(this: *const Decimal128) -> bool {
    ((*this).w[1] & 0x7c00_0000_0000_0000) == 0x7c00_0000_0000_0000
}

/// `bool to_int(int64_t&) const noexcept`: truncating conversion, accepted
/// only when no flag was raised.
#[export_name = "_ZNK5realm10Decimal1286to_intERl"]
pub unsafe extern "C" fn to_int(this: *const Decimal128, i: *mut i64) -> bool {
    let mut res: i64 = 0;
    let mut flags: Flags = 0;
    let x = *this;
    __bid128_to_int64_int(&mut res, &x, &mut flags);
    if flags == 0 {
        *i = res;
        return true;
    }
    false
}

/// `operator==`: nulls are equal, then BID quiet equality, then NaNs compare
/// by their bits.
#[export_name = "_ZNK5realm10Decimal128eqERKS0_"]
pub unsafe extern "C" fn eq(this: *const Decimal128, rhs: *const Decimal128) -> bool {
    if is_null(this) && is_null(rhs) {
        return true;
    }
    let mut flags: Flags = 0;
    let mut ret: i32 = 0;
    let l = *this;
    let r = *rhs;
    __bid128_quiet_equal(&mut ret, &l, &r, &mut flags);
    if ret != 0 {
        return true;
    }
    if is_nan(this) && is_nan(rhs) {
        return (*this).w[1] == (*rhs).w[1] && (*this).w[0] == (*rhs).w[0];
    }
    false
}

#[export_name = "_ZNK5realm10Decimal128neERKS0_"]
pub unsafe extern "C" fn ne(this: *const Decimal128, rhs: *const Decimal128) -> bool {
    !eq(this, rhs)
}

/// `int compare(const Decimal128&) const noexcept`: BID order, with NaNs
/// first and ordered among themselves by their bits.
#[export_name = "_ZNK5realm10Decimal1287compareERKS0_"]
pub unsafe extern "C" fn compare(this: *const Decimal128, rhs: *const Decimal128) -> i32 {
    let mut flags: Flags = 0;
    let mut ret: i32 = 0;
    let l = *this;
    let r = *rhs;
    __bid128_quiet_less(&mut ret, &l, &r, &mut flags);
    if ret != 0 {
        return -1;
    }
    __bid128_quiet_greater(&mut ret, &l, &r, &mut flags);
    if ret != 0 {
        return 1;
    }
    let lhs_is_nan = is_nan(this);
    let rhs_is_nan = is_nan(rhs);
    if !lhs_is_nan && !rhs_is_nan {
        return 0;
    }
    if lhs_is_nan && rhs_is_nan {
        let (a, b) = (&*this, &*rhs);
        if a.w[1] == b.w[1] {
            return if a.w[0] == b.w[0] {
                0
            } else if a.w[0] < b.w[0] {
                -1
            } else {
                1
            };
        }
        return if a.w[1] < b.w[1] { -1 } else { 1 };
    }
    if lhs_is_nan {
        -1
    } else {
        1
    }
}

#[export_name = "_ZNK5realm10Decimal128ltERKS0_"]
pub unsafe extern "C" fn lt(this: *const Decimal128, rhs: *const Decimal128) -> bool {
    compare(this, rhs) < 0
}
#[export_name = "_ZNK5realm10Decimal128gtERKS0_"]
pub unsafe extern "C" fn gt(this: *const Decimal128, rhs: *const Decimal128) -> bool {
    compare(this, rhs) > 0
}
#[export_name = "_ZNK5realm10Decimal128leERKS0_"]
pub unsafe extern "C" fn le(this: *const Decimal128, rhs: *const Decimal128) -> bool {
    compare(this, rhs) <= 0
}
#[export_name = "_ZNK5realm10Decimal128geERKS0_"]
pub unsafe extern "C" fn ge(this: *const Decimal128, rhs: *const Decimal128) -> bool {
    compare(this, rhs) >= 0
}

// --- arithmetic ---------------------------------------------------------------

unsafe fn do_multiply(x: Decimal128, mul: Decimal128) -> Decimal128 {
    let mut flags: Flags = 0;
    let mut res = D0;
    __bid128_mul(&mut res, &x, &mul, &mut flags);
    res
}

unsafe fn do_divide(x: Decimal128, div: Decimal128) -> Decimal128 {
    let mut flags: Flags = 0;
    let mut res = D0;
    __bid128_div(&mut res, &x, &div, &mut flags);
    res
}

unsafe fn from_i64(v: i64) -> Decimal128 {
    let mut d = D0;
    ctor_i64(&mut d, v);
    d
}

unsafe fn from_u64(v: u64) -> Decimal128 {
    let mut d = D0;
    ctor_u64(&mut d, v);
    d
}

#[export_name = "_ZNK5realm10Decimal128mlEl"]
pub unsafe extern "C" fn mul_i64(this: *const Decimal128, mul: i64) -> Decimal128 {
    do_multiply(*this, from_i64(mul))
}
#[export_name = "_ZNK5realm10Decimal128mlEm"]
pub unsafe extern "C" fn mul_usize(this: *const Decimal128, mul: usize) -> Decimal128 {
    do_multiply(*this, from_u64(mul as u64))
}
#[export_name = "_ZNK5realm10Decimal128mlEi"]
pub unsafe extern "C" fn mul_int(this: *const Decimal128, mul: i32) -> Decimal128 {
    do_multiply(*this, from_i64(mul as i64))
}
#[export_name = "_ZNK5realm10Decimal128mlES0_"]
pub unsafe extern "C" fn mul_dec(this: *const Decimal128, mul: Decimal128) -> Decimal128 {
    do_multiply(*this, mul)
}

#[export_name = "_ZNK5realm10Decimal128dvEl"]
pub unsafe extern "C" fn div_i64(this: *const Decimal128, div: i64) -> Decimal128 {
    do_divide(*this, from_i64(div))
}
#[export_name = "_ZNK5realm10Decimal128dvEm"]
pub unsafe extern "C" fn div_usize(this: *const Decimal128, div: usize) -> Decimal128 {
    do_divide(*this, from_u64(div as u64))
}
#[export_name = "_ZNK5realm10Decimal128dvEi"]
pub unsafe extern "C" fn div_int(this: *const Decimal128, div: i32) -> Decimal128 {
    do_divide(*this, from_i64(div as i64))
}
#[export_name = "_ZNK5realm10Decimal128dvES0_"]
pub unsafe extern "C" fn div_dec(this: *const Decimal128, div: Decimal128) -> Decimal128 {
    do_divide(*this, div)
}

#[export_name = "_ZN5realm10Decimal128pLES0_"]
pub unsafe extern "C" fn add_assign(this: *mut Decimal128, rhs: Decimal128) -> *mut Decimal128 {
    let mut flags: Flags = 0;
    let x = *this;
    let mut res = D0;
    __bid128_add(&mut res, &x, &rhs, &mut flags);
    *this = res;
    this
}

#[export_name = "_ZN5realm10Decimal128mIES0_"]
pub unsafe extern "C" fn sub_assign(this: *mut Decimal128, rhs: Decimal128) -> *mut Decimal128 {
    let mut flags: Flags = 0;
    let x = *this;
    let mut res = D0;
    __bid128_sub(&mut res, &x, &rhs, &mut flags);
    *this = res;
    this
}

// --- strings ------------------------------------------------------------------

/// `static bool is_valid_str(StringData) noexcept`: parses to something
/// other than NaN.
#[export_name = "_ZN5realm10Decimal12812is_valid_strENS_10StringDataE"]
pub unsafe extern "C" fn is_valid_str(str: StringData) -> bool {
    let mut flags: Flags = 0;
    let mut tmp = D0;
    __bid128_from_string(&mut tmp, str.data, &mut flags);
    (tmp.w[1] & 0x7c00_0000_0000_0000) != 0x7c00_0000_0000_0000
}

/// `util::to_string(T)`: `Printable(value).str()`. `kind` is the Printable
/// type tag (Int or Uint); the value goes in the union at offset 8.
unsafe fn util_to_string(kind: i32, value: u64) -> Vec<u8> {
    use crate::abi::layout as L;
    let mut printable = [0u64; 3];
    let p = printable.as_mut_ptr().cast::<u8>();
    (p.add(L::Printable_m_type) as *mut i32).write(kind);
    (p.add(L::Printable_m_uint) as *mut u64).write(value);
    let mut s = crate::cxx::StdStringObj::new();
    let sp = s.ptr();
    crate::to_string::printable_str(sp, p.cast());
    s.constructed(|q| unsafe { crate::unicode::std_string_dispose(q) });
    let data = *(sp as *const *const u8);
    let len = *(sp.add(8) as *const usize);
    let v = core::slice::from_raw_parts(data, len).to_vec();
    s.destroy();
    v
}

/// `std::string to_string() const noexcept`. A coefficient that needs the
/// high word goes through `bid128_to_string`; otherwise the digits are laid
/// out with an optional decimal point and `E` exponent, as the C++ does.
///
/// The text is built in Rust and copied into the returned string once, so
/// the intermediate `std::string`s of the C++ (and their heap traffic) are
/// not reproduced; this runs only for query descriptions and logging, never
/// before a file is written.
#[export_name = "_ZNK5realm10Decimal1289to_stringB5cxx11Ev"]
pub unsafe extern "C" fn to_string(ret: *mut u8, this: *const Decimal128) -> *mut u8 {
    let text = to_string_bytes(this);
    crate::unicode::std_string_from_bytes(ret, &text);
    ret
}

unsafe fn to_string_bytes(this: *const Decimal128) -> Vec<u8> {
    use crate::abi::layout as L;
    if is_null(this) {
        return b"NULL".to_vec();
    }
    let mut coefficient = D0;
    let mut exponen: i32 = 0;
    let mut sign = false;
    unpack(this, &mut coefficient, &mut exponen, &mut sign);
    if coefficient.w[1] != 0 {
        let mut buffer = [0u8; 64];
        let mut flags: Flags = 0;
        let x = *this;
        __bid128_to_string(buffer.as_mut_ptr(), &x, &mut flags);
        let n = strlen(buffer.as_ptr());
        return buffer[..n].to_vec();
    }

    let mut ret = Vec::new();
    if sign {
        ret.push(b'-');
    }
    // NaN or infinity
    let w1 = (*this).w[1];
    if (w1 & 0x7800_0000_0000_0000) == 0x7800_0000_0000_0000 {
        if (w1 & 0x7c00_0000_0000_0000) == 0x7c00_0000_0000_0000 {
            ret.extend_from_slice(b"NaN");
        } else {
            ret.extend_from_slice(b"Inf");
        }
        return ret;
    }

    let digits = util_to_string(L::Printable_Type_Uint, coefficient.w[0]);
    let mut digits_before = digits.len();
    while digits_before > 1 && exponen != 0 {
        digits_before -= 1;
        exponen += 1;
    }
    ret.extend_from_slice(&digits[..digits_before]);
    if digits_before < digits.len() {
        ret.push(b'.');
        ret.extend_from_slice(&digits[digits_before..]);
    }
    if exponen != 0 {
        ret.push(b'E');
        ret.extend_from_slice(&util_to_string(L::Printable_Type_Int, exponen as i64 as u64));
    }
    ret
}

// --- narrowing and unpacking --------------------------------------------------

/// `std::optional<Bid32> to_bid32() const noexcept`: empty when the
/// conversion raised anything but inexact. The payload of an empty optional
/// is indeterminate in the C++ (stack bytes); it is 0 here.
#[export_name = "_ZNK5realm10Decimal1288to_bid32Ev"]
pub unsafe extern "C" fn to_bid32(this: *const Decimal128) -> OptBid32 {
    if is_null(this) {
        return OptBid32 { u: DECIMAL_NULL_32, engaged: true };
    }
    let mut flags: Flags = 0;
    let mut buffer: u32 = 0;
    let tmp = *this;
    __bid128_to_bid32(&mut buffer, &tmp, &mut flags);
    if flags & !BID_INEXACT_EXCEPTION != 0 {
        return OptBid32 { u: 0, engaged: false };
    }
    OptBid32 { u: buffer, engaged: true }
}

/// `std::optional<Bid64> to_bid64() const noexcept`, as `to_bid32`.
#[export_name = "_ZNK5realm10Decimal1288to_bid64Ev"]
pub unsafe extern "C" fn to_bid64(this: *const Decimal128) -> OptBid64 {
    if is_null(this) {
        return OptBid64 { w: DECIMAL_NULL_64, engaged: true };
    }
    let mut flags: Flags = 0;
    let mut buffer: u64 = 0;
    let tmp = *this;
    __bid128_to_bid64(&mut buffer, &tmp, &mut flags);
    if flags & !BID_INEXACT_EXCEPTION != 0 {
        return OptBid64 { w: 0, engaged: false };
    }
    OptBid64 { w: buffer, engaged: true }
}

/// `void unpack(Bid128& coefficient, int& exponent, bool& sign) const noexcept`.
#[export_name = "_ZNK5realm10Decimal1286unpackERNS0_6Bid128ERiRb"]
pub unsafe extern "C" fn unpack(this: *const Decimal128, coefficient: *mut Bid128, exponent: *mut i32, sign: *mut bool) {
    let d = &*this;
    *sign = (d.w[1] & MASK_SIGN) != 0;
    let mut exp = (d.w[1] & MASK_EXP) as i64;
    exp >>= DECIMAL_COEFF_HIGH_BITS;
    *exponent = (exp as i32).wrapping_sub(DECIMAL_EXPONENT_BIAS_128);
    (*coefficient).w[0] = coefficient_low(d);
    (*coefficient).w[1] = coefficient_high(d);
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
