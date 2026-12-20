//! Port of `realm/unicode.cpp`: UTF-8 helpers and the case-insensitive string
//! predicates used by `[c]` queries (`==[c]`, `BEGINSWITH[c]`, `ENDSWITH[c]`,
//! `CONTAINS[c]`, `LIKE[c]`) and by the string search index.
//!
//! Nothing here writes to the file. The query paths are judged through the
//! `query` verb's stdout (trace `queries_case`).
//!
//! ABI notes (x86-64 SysV, GCC):
//! * `StringData` (16 bytes, two INTEGER eightbytes) is passed by value in two
//!   registers. `StringDataV` below has that layout.
//! * `case_map` returns `util::Optional<std::string>` (40 bytes) or `std::string`
//!   (32 bytes) through a hidden sret pointer passed first. rax returns it too.
//! * `char` and `bool` parameters are taken as `i32` and truncated. GCC does not
//!   promise to extend sub-int arguments, but rustc's `u8`/`bool` parameters
//!   assume that it does.

use crate::cxx::operator_new;
use crate::abi::layout as L;
use crate::string_data::{matchlike_ins, StringData};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringDataV {
    pub data: *const u8,
    pub size: usize,
}
const _: () = assert!(core::mem::size_of::<StringDataV>() == L::StringData_SIZE);

impl StringDataV {
    #[inline(always)]
    fn is_null(&self) -> bool {
        self.data.is_null()
    }
    #[inline(always)]
    unsafe fn at(&self, i: usize) -> u8 {
        *self.data.add(i)
    }
    #[inline(always)]
    fn substr(&self, i: usize, n: usize) -> StringDataV {
        StringDataV { data: self.data.wrapping_add(i), size: n }
    }
}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, size: usize);
    fn strlen(s: *const u8) -> usize;
}

// clang-format off
static LENGTHS: [u8; 256] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 1, 1,
];

/// `size_t realm::sequence_length(char lead)`
#[export_name = "_ZN5realm15sequence_lengthEc"]
pub extern "C" fn sequence_length(lead: i32) -> usize {
    LENGTHS[lead as u8 as usize] as usize
}

/// `uint32_t realm::utf8value(const char* character)`. Like the C++, it does not
/// check for invalid UTF-8 and may read past the end of the string.
#[export_name = "_ZN5realm9utf8valueEPKc"]
pub unsafe extern "C" fn utf8value(character: *const u8) -> u32 {
    let c = character;
    let len = LENGTHS[*c as usize] as usize;
    let mut res: u32 = *c as u32;
    if len == 1 {
        return res;
    }
    res &= 0x3f >> (len - 1);
    for i in 1..len {
        res = (res << 6) | (*c.add(i) as u32 & 0x3f);
    }
    res
}

/// `equal_sequence(const char*& begin, const char* end, const char* begin2)`
/// (external linkage in the C++, but not declared in any header and unreferenced
/// outside unicode.cpp, so it is not exported).
#[inline(always)]
unsafe fn equal_sequence(begin: &mut *const u8, end: *const u8, begin2: *const u8) -> bool {
    let b = *begin;
    if *b != *begin2 {
        return false;
    }
    let mut i: usize = 1;
    if (*b & 0x80) != 0 {
        // All following bytes matching '10xxxxxx' are part of this character.
        while b.add(i) != end {
            if (*b.add(i) & (0x80 + 0x40)) != 0x80 {
                break;
            }
            if *b.add(i) != *begin2.add(i) {
                return false;
            }
            i += 1;
        }
    }
    *begin = b.add(i);
    true
}

/// The non-Windows body of `case_map(StringData, bool)`, writing into `result`,
/// a buffer of `source.size` bytes. Returns false where the C++ returns `{}`.
/// Each UTF-8 character keeps its byte length: only ASCII and some Latin-1
/// supplement letters (2-byte sequences) are mapped. 3- and 4-byte sequences
/// are copied after their continuation bytes are checked.
unsafe fn case_map_into(source: StringDataV, upper: bool, result: *mut u8) -> bool {
    let sz = source.size;
    let mut i: usize = 0;
    while i < sz {
        let mut c: u8 = source.at(i);
        let int_val: u32 = c as u32; // traits::to_int_type(char) is (unsigned char)

        // `copy_bytes(n)` lambda; mirrors its in-place advance of `i` and `c`.
        macro_rules! copy_bytes {
            ($n:expr) => {{
                let n: usize = $n;
                if i + n > sz {
                    false
                } else {
                    let mut ok = true;
                    for _j in 1..n {
                        *result.add(i) = c;
                        i += 1;
                        c = source.at(i);
                        if (c & 0xC0) != 0x80 {
                            ok = false;
                            break;
                        }
                    }
                    ok
                }
            }};
        }

        if int_val < 0x80 {
            // ASCII
            if upper && (b'a'..=b'z').contains(&c) {
                c -= 0x20;
            } else if !upper && (b'A'..=b'Z').contains(&c) {
                c += 0x20;
            }
        } else if (int_val & 0xE0) == 0xc0 {
            // 2 byte utf-8
            if i + 2 > sz {
                return false;
            }
            c = source.at(i + 1);
            if (c & 0xC0) != 0x80 {
                return false;
            }
            let mut u: u32 = ((int_val << 6) + (c as u32 & 0x3F)) & 0x7FF;
            // Some Latin-1 supplement characters
            if upper && (0xE0..=0xFE).contains(&u) && u != 0xF7 {
                u -= 0x20;
            } else if !upper && (0xC0..=0xDE).contains(&u) && u != 0xD7 {
                u += 0x20;
            }
            *result.add(i) = ((u >> 6) | 0xC0) as u8;
            i += 1;
            c = ((u & 0x3f) | 0x80) as u8;
        } else if (int_val & 0xF0) == 0xE0 {
            // 3 byte utf-8
            if !copy_bytes!(3) {
                return false;
            }
        } else if (int_val & 0xF8) == 0xF0 {
            // 4 byte utf-8
            if !copy_bytes!(4) {
                return false;
            }
        } else {
            return false;
        }
        *result.add(i) = c;
        i += 1;
    }
    true
}

/// `std::string s; s.resize(n);` on the uninitialized 32 bytes at `s` (libstdc++).
/// Returns the data pointer. The heap behaviour matches the C++ on purpose:
/// `_M_create` doubles the SSO capacity (15 → 30) when `n` falls in (15, 30), and
/// the buffer comes from `operator new(cap + 1)`. The heap matters because
/// `Array::do_write_deep` builds nodes in malloc'd memory at compaction and copies
/// their padding to the file, so the allocation sequence can reach the bytes.
pub(crate) unsafe fn std_string_init_resized(s: *mut u8, n: usize) -> *mut u8 {
    let local = s.add(L::StdString_local_buf);
    let p: *mut u8 = if n <= L::StdString_local_capacity {
        local
    } else {
        let old = L::StdString_local_capacity;
        let cap = if n < 2 * old { 2 * old } else { n };
        let p = operator_new(cap + 1);
        (s.add(L::StdString_heap_capacity) as *mut usize).write(cap);
        p
    };
    core::ptr::write_bytes(p, 0, n + 1);
    (s.add(L::StdString_ptr) as *mut *mut u8).write(p);
    (s.add(L::StdString_len) as *mut usize).write(n);
    p
}

/// `std::string(const char* p, size_t n)` on the uninitialized 32 bytes at `s`
/// (libstdc++ `_M_construct`). A heap buffer gets capacity exactly `n`: there
/// is no SSO doubling here, because `_M_create` sees an old capacity of 0.
pub(crate) unsafe fn std_string_from_bytes(s: *mut u8, bytes: &[u8]) {
    let n = bytes.len();
    let p: *mut u8 = if n <= L::StdString_local_capacity {
        s.add(L::StdString_local_buf)
    } else {
        let p = operator_new(n + 1);
        (s.add(L::StdString_heap_capacity) as *mut usize).write(n);
        p
    };
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), p, n);
    *p.add(n) = 0;
    (s.add(L::StdString_ptr) as *mut *mut u8).write(p);
    (s.add(L::StdString_len) as *mut usize).write(n);
}

/// `std::string` constructed from `""` (SSO, no allocation).
unsafe fn std_string_init_empty(s: *mut u8) {
    let local = s.add(L::StdString_local_buf);
    *local = 0;
    (s.add(L::StdString_ptr) as *mut *mut u8).write(local);
    (s.add(L::StdString_len) as *mut usize).write(0);
}

/// `std::string::~basic_string()` (`_M_dispose`: sized delete of a heap buffer).
pub(crate) unsafe fn std_string_dispose(s: *mut u8) {
    let p = *(s.add(L::StdString_ptr) as *const *mut u8);
    if p != s.add(L::StdString_local_buf) {
        let cap = *(s.add(L::StdString_heap_capacity) as *const usize);
        operator_delete(p, cap + 1);
    }
}

/// The body of `case_map(source, upper)` building its `std::string result`
/// at `s`. On failure the string is destroyed (as the C++ local is) and
/// false is returned; `s` is then uninitialized again.
unsafe fn case_map_string(s: *mut u8, source: StringDataV, upper: bool) -> bool {
    let p = std_string_init_resized(s, source.size);
    if case_map_into(source, upper, p) {
        true
    } else {
        std_string_dispose(s);
        false
    }
}

/// `util::Optional<std::string> realm::case_map(StringData source, bool upper)`
#[export_name = "_ZN5realm8case_mapB5cxx11ENS_10StringDataEb"]
pub unsafe extern "C" fn case_map(out: *mut u8, source: StringDataV, upper: i32) -> *mut u8 {
    // The C++ builds a local string and move-constructs the optional from it:
    // a heap buffer is handed over, so building it in place allocates the same.
    let ok = case_map_string(out, source, upper as u8 != 0);
    *out.add(L::OptionalStdString_engaged) = ok as u8;
    out
}

/// `std::string realm::case_map(StringData source, bool upper, IgnoreErrorsTag)`
/// — `case_map(source, upper).value_or("")`.
#[export_name = "_ZN5realm8case_mapB5cxx11ENS_10StringDataEbNS_15IgnoreErrorsTagE"]
pub unsafe extern "C" fn case_map_ignore_errors(out: *mut u8, source: StringDataV, upper: i32, _tag: i32) -> *mut u8 {
    if !case_map_string(out, source, upper as u8 != 0) {
        std_string_init_empty(out);
    }
    out
}

/// `bool realm::equal_case_fold(StringData haystack, const char* needle_upper, const char* needle_lower)`
#[export_name = "_ZN5realm15equal_case_foldENS_10StringDataEPKcS2_"]
pub unsafe extern "C" fn equal_case_fold(haystack: StringDataV, needle_upper: *const u8, needle_lower: *const u8) -> bool {
    // Fast byte-wise pass first...
    for i in 0..haystack.size {
        let c = haystack.at(i);
        if *needle_lower.add(i) != c && *needle_upper.add(i) != c {
            return false;
        }
    }
    // ...then one whole UTF-8 character at a time.
    let begin = haystack.data;
    let end = begin.wrapping_add(haystack.size);
    let mut i = begin;
    while i != end {
        let off = i.offset_from(begin) as usize;
        if !equal_sequence(&mut i, end, needle_lower.add(off)) && !equal_sequence(&mut i, end, needle_upper.add(off)) {
            return false;
        }
    }
    true
}

/// `size_t realm::search_case_fold(StringData haystack, const char* needle_upper,
///                                 const char* needle_lower, size_t needle_size)`
#[export_name = "_ZN5realm16search_case_foldENS_10StringDataEPKcS2_m"]
pub unsafe extern "C" fn search_case_fold(
    haystack: StringDataV,
    needle_upper: *const u8,
    needle_lower: *const u8,
    needle_size: usize,
) -> usize {
    let mut i: usize = 0;
    while needle_size <= haystack.size.wrapping_sub(i) {
        if equal_case_fold(haystack.substr(i, needle_size), needle_upper, needle_lower) {
            return i;
        }
        i += 1;
    }
    haystack.size // Not found
}

/// `bool realm::contains_ins(StringData haystack, const char* needle_upper, const char* needle_lower,
///                           size_t needle_size, const std::array<uint8_t, 256>& charmap)`
/// — Boyer-Moore-Horspool with the caller's skip table.
#[export_name = "_ZN5realm12contains_insENS_10StringDataEPKcS2_mRKSt5arrayIhLm256EE"]
pub unsafe extern "C" fn contains_ins(
    haystack: StringDataV,
    needle_upper: *const u8,
    needle_lower: *const u8,
    needle_size: usize,
    charmap: &[u8; 256],
) -> bool {
    if needle_size == 0 {
        return haystack.size != 0;
    }
    let last_char_pos = needle_size - 1;
    let last_u = *needle_upper.add(last_char_pos);
    let last_l = *needle_lower.add(last_char_pos);
    let mut p = last_char_pos;
    while p < haystack.size {
        let c = haystack.at(p);
        if c == last_u || c == last_l {
            // size_t arithmetic: `p - needle_size` wraps when p == last_char_pos, and `+ 1` brings it back.
            let candidate = haystack.substr(p.wrapping_sub(needle_size).wrapping_add(1), needle_size);
            if equal_case_fold(candidate, needle_upper, needle_lower) {
                return true;
            }
        }
        if charmap[c as usize] == 0 {
            p += needle_size;
        } else {
            p += charmap[c as usize] as usize;
        }
    }
    false
}

#[inline(always)]
unsafe fn like_ins(text: StringDataV, pattern_upper: StringDataV, pattern_lower: StringDataV) -> bool {
    matchlike_ins(
        &StringData { data: text.data, size: text.size },
        &StringData { data: pattern_upper.data, size: pattern_upper.size },
        &StringData { data: pattern_lower.data, size: pattern_lower.size },
    )
}

/// `bool realm::string_like_ins(StringData text, StringData upper, StringData lower) noexcept`
#[export_name = "_ZN5realm15string_like_insENS_10StringDataES0_S0_"]
pub unsafe extern "C" fn string_like_ins3(text: StringDataV, upper: StringDataV, lower: StringDataV) -> bool {
    if text.is_null() || lower.is_null() {
        return text.is_null() && lower.is_null();
    }
    // The C++ passes (text, lower, upper): `lower` is matchlike_ins's first pattern.
    like_ins(text, lower, upper)
}

/// `bool realm::string_like_ins(StringData text, StringData pattern) noexcept`
#[export_name = "_ZN5realm15string_like_insENS_10StringDataES0_"]
pub unsafe extern "C" fn string_like_ins2(text: StringDataV, pattern: StringDataV) -> bool {
    if text.is_null() || pattern.is_null() {
        return text.is_null() && pattern.is_null();
    }
    // std::string upper = case_map(pattern, true, IgnoreErrors); likewise lower.
    // u64 storage: std::string's words need 8-byte alignment.
    let mut upper = [0u64; L::StdString_SIZE / 8];
    let mut lower = [0u64; L::StdString_SIZE / 8];
    let upper = upper.as_mut_ptr() as *mut u8;
    let lower = lower.as_mut_ptr() as *mut u8;
    case_map_ignore_errors(upper, pattern, 1, 0);
    case_map_ignore_errors(lower, pattern, 0, 0);
    let up = *(upper.add(L::StdString_ptr) as *const *const u8);
    let lp = *(lower.add(L::StdString_ptr) as *const *const u8);
    // The C++ passes `lower.c_str()` / `upper.c_str()`, which become StringData
    // through `StringData(const char*)`: the length is strlen, not size().
    let l = StringDataV { data: lp, size: strlen(lp) };
    let u = StringDataV { data: up, size: strlen(up) };
    let r = like_ins(text, l, u);
    // Destroyed in reverse order of construction.
    std_string_dispose(lower);
    std_string_dispose(upper);
    r
}
