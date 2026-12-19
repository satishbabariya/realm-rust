//! Port of `realm/array_with_find.cpp`.
//!
//! Only two of its out-of-line functions are referenced by any other object in
//! the build: `first_set_bit` and `first_set_bit64`, which the bit-parallel
//! search templates (`find_zero`, `find_gtlt_magic`, ... in
//! array_with_find.hpp, instantiated in array.o, array_integer.o, query.o,
//! array_timestamp.o) use to turn a match mask into an element index.
//!
//! The weak `find<Equal>` instance is emitted only here, and its one caller in
//! the link is the Rust `ArrayIntNull` port, so it is defined below too.
//!
//! `ArrayWithFind::find(int, ...)` and `find_all(...)` are referenced by no
//! object (every caller uses the header templates directly), so they are dead
//! in this link and not ported; see JOURNAL.

/// `size_t ArrayWithFind::first_set_bit(uint32_t v) const` — De Bruijn
/// multiply. `INT_MIN` is special-cased in the C++ (`v & -v` would overflow).
#[export_name = "_ZNK5realm13ArrayWithFind13first_set_bitEj"]
pub extern "C" fn first_set_bit(_this: *const u8, v: u32) -> usize {
    if v as i32 == i32::MIN {
        return 31;
    }
    const DEBRUIJN: [usize; 32] = [
        0, 1, 28, 2, 29, 14, 24, 3, 30, 22, 20, 15, 25, 17, 4, 8, 31, 27, 13, 23, 21, 19, 16, 7, 26, 12, 18, 6, 11,
        5, 10, 9,
    ];
    let lowest = v & (v as i32).wrapping_neg() as u32;
    DEBRUIJN[(lowest.wrapping_mul(0x077C_B531) >> 27) as usize]
}

/// `size_t ArrayWithFind::first_set_bit64(int64_t v) const`
#[export_name = "_ZNK5realm13ArrayWithFind15first_set_bit64El"]
pub extern "C" fn first_set_bit64(this: *const u8, v: i64) -> usize {
    let v0 = v as u32;
    if v0 != 0 {
        return first_set_bit(this, v0);
    }
    let v1 = ((v as u64) >> 32) as u32;
    first_set_bit(this, v1) + 32
}

/// `template <class cond> bool ArrayWithFind::find(int64_t value, size_t start,
/// size_t end, size_t baseindex, QueryStateBase*) const` for `cond = Equal`
/// (`find_optimized<Equal, width>`).
///
/// The C++ searches several elements per word (bit tricks / SSE), but it reports
/// matches one by one in increasing index order through `state->match(i +
/// baseindex)` and stops (returning false) when `match` does. A scalar scan
/// makes the same calls. Mirrored exactly: the bounds early-outs, and the
/// width-0 "every element matches" path, which honours `limit - match_count`
/// and then returns TRUE even if the limit was hit.
#[cfg(not(test))]
#[export_name = "_ZNK5realm13ArrayWithFind4findINS_5EqualEEEblmmmPNS_14QueryStateBaseE"]
pub unsafe extern "C" fn find_equal(
    this: *const *const u8,
    value: i64,
    start: usize,
    mut end: usize,
    baseindex: usize,
    state: *mut u8,
) -> bool {
    use crate::abi::array::ArrayPtr;
    use crate::abi::layout as L;

    let a = ArrayPtr(*this as *mut u8);
    let size = a.size();
    if end == usize::MAX {
        end = size;
    }
    if !(size > start && start < end) {
        return true;
    }
    let (lbound, ubound) = bounds_for_width(a.width());
    // Equal::can_match
    if !(value >= lbound && value <= ubound) {
        return true;
    }
    let state_match = |i: usize| -> bool {
        let vptr = *(state as *const *const u8);
        let f: unsafe extern "C" fn(*mut u8, usize) -> bool =
            core::mem::transmute(*(vptr.add(L::QueryStateBase_match_VSLOT) as *const *const u8));
        f(state, i)
    };
    // Equal::will_match → find_all_will_match
    if value == 0 && ubound == 0 && lbound == 0 {
        let match_count = *(state.add(L::QueryStateFindFirst_m_match_count) as *const usize);
        let limit = *(state.add(L::QueryStateFindFirst_m_limit) as *const usize);
        let process = limit.wrapping_sub(match_count);
        let end2 = if end - start > process { start + process } else { end };
        for i in start..end2 {
            if !state_match(i.wrapping_add(baseindex)) {
                return false;
            }
        }
        return true;
    }
    for i in start..end {
        if a.get(i) == value && !state_match(i.wrapping_add(baseindex)) {
            return false;
        }
    }
    true
}

/// `Array::lbound_for_width` / `ubound_for_width`
#[cfg(not(test))]
fn bounds_for_width(width: u8) -> (i64, i64) {
    match width {
        0 => (0, 0),
        1 => (0, 1),
        2 => (0, 3),
        4 => (0, 15),
        8 => (-0x80, 0x7F),
        16 => (-0x8000, 0x7FFF),
        32 => (-0x8000_0000, 0x7FFF_FFFF),
        _ => (i64::MIN, i64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_trailing_zeros() {
        let p = core::ptr::null();
        for s in 0..32 {
            for extra in [0u32, 0xFFFF_FFFF, 0x8000_0000, 0x1234_5678] {
                let v = (1u32 << s) | (extra & !((1u32 << s) - 1).wrapping_add(0) & (u32::MAX << s));
                assert_eq!(first_set_bit(p, v), v.trailing_zeros() as usize, "v={v:#x}");
            }
        }
        for s in 0..64 {
            let v = (1i64 << s) | (0x7000_0000_0000_0000i64 & (i64::MAX << s));
            assert_eq!(first_set_bit64(p, v), (v as u64).trailing_zeros() as usize, "v={v:#x}");
        }
    }
}
