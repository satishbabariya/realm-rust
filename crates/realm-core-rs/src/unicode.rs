//! Port of `realm/unicode.cpp`: UTF-8 helpers and the case-insensitive string
//! predicates used by `[c]` queries (`==[c]`, `BEGINSWITH[c]`, `ENDSWITH[c]`,
//! `CONTAINS[c]`, `LIKE[c]`) and by the string search index.
//!
//! Nothing here writes to the file. The query paths are judged through the
//! `query` verb's stdout (trace `queries_case`).
//!
//! ABI notes (x86-64 SysV, GCC):
//! * `StringData` (16 bytes, two INTEGER eightbytes) is passed by value in two
//!   registers. `StringData` below has that layout.
//! * `case_map` returns `util::Optional<std::string>` (40 bytes) or `std::string`
//!   (32 bytes) through a hidden sret pointer passed first. rax returns it too.
//! * `char` and `bool` parameters are taken as `i32` and truncated. GCC does not
//!   promise to extend sub-int arguments, but rustc's `u8`/`bool` parameters
//!   assume that it does.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::StdStringObj;
use crate::libstdcxx::StdString;
use crate::serializer::s_bytes;
use crate::string_data::like;
pub use crate::types::StringData;
pub use crate::types::StringData as StringDataV;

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
/// check for invalid UTF-8.
///
/// # Safety
/// The bytes that the first one asks for must be readable at `character`, even if the
/// string ends before.
#[export_name = "_ZN5realm9utf8valueEPKc"]
pub unsafe extern "C" fn utf8value(character: *const u8) -> u32 {
    // SAFETY: same contract.
    let bytes = unsafe { core::slice::from_raw_parts(character, LENGTHS[*character as usize] as usize) };
    match bytes {
        [c] => u32::from(*c),
        _ => {
            let first = u32::from(bytes[0]) & (0x3f >> (bytes.len() - 1));
            bytes[1..].iter().fold(first, |res, b| (res << 6) | (u32::from(*b) & 0x3f))
        }
    }
}

/// `equal_sequence(const char*& begin, const char* end, const char* begin2)`: the
/// length of the first character of `a` if `b` starts with it too.
fn equal_sequence(a: &[u8], b: &[u8]) -> Option<usize> {
    let mut len = 1;
    if a[0] & 0x80 != 0 {
        // All following bytes matching '10xxxxxx' are part of this character.
        len += a[1..].iter().take_while(|&&c| c & 0xc0 == 0x80).count();
    }
    (a[..len] == b[..len]).then_some(len)
}

/// The non-Windows body of `case_map(StringData, bool)`. `result` is as long as
/// `source`. Returns false where the C++ returns `{}`. Each UTF-8 character keeps
/// its byte length: only ASCII and some Latin-1 supplement letters (2-byte
/// sequences) are mapped. 3- and 4-byte sequences are copied after their
/// continuation bytes are checked.
fn case_map_into(source: &[u8], upper: bool, result: &mut [u8]) -> bool {
    let mut i = 0;
    while let Some(&c) = source.get(i) {
        let len = match c {
            _ if c < 0x80 => 1,
            _ if c & 0xE0 == 0xC0 => 2,
            _ if c & 0xF0 == 0xE0 => 3,
            _ if c & 0xF8 == 0xF0 => 4,
            _ => return false,
        };
        let Some(char) = source.get(i..i + len) else { return false };
        if char[1..].iter().any(|b| b & 0xC0 != 0x80) {
            return false;
        }
        let out = &mut result[i..i + len];
        match *char {
            [c] if upper => out[0] = c.to_ascii_uppercase(),
            [c] => out[0] = c.to_ascii_lowercase(),
            [c0, c1] => {
                let mut u = u32::from(c0 & 0x1F) << 6 | u32::from(c1 & 0x3F);
                // Some Latin-1 supplement characters
                if upper && (0xE0..=0xFE).contains(&u) && u != 0xF7 {
                    u -= 0x20;
                } else if !upper && (0xC0..=0xDE).contains(&u) && u != 0xD7 {
                    u += 0x20;
                }
                out.copy_from_slice(&[(u >> 6) as u8 | 0xC0, (u & 0x3F) as u8 | 0x80]);
            }
            _ => out.copy_from_slice(char),
        }
        i += len;
    }
    true
}

/// `std::string s; s.resize(n);` at `s`. Returns the data pointer. The heap
/// behaviour matches the C++ on purpose: `Array::do_write_deep` builds nodes in
/// malloc'd memory at compaction and copies their padding to the file, so the
/// allocation sequence can reach the bytes.
///
/// # Safety
/// `s` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn std_string_init_resized(s: *mut u8, n: usize) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { StdString::construct_resized(s.cast(), n) }.as_mut_ptr() // Throws
}

/// `std::string(const char* p, size_t n)` at `s`.
///
/// # Safety
/// `s` must be writable for a `std::string`, which must stay in place.
pub(crate) unsafe fn std_string_from_bytes(s: *mut u8, bytes: &[u8]) {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(s.cast(), bytes) } // Throws
}

/// `std::string::~basic_string()`.
///
/// # Safety
/// `s` must be a constructed `std::string` that is not used again.
pub(crate) unsafe fn std_string_dispose(s: *mut u8) {
    // SAFETY: same contract.
    unsafe { StdString::destroy(s.cast()) }
}

/// The body of `case_map(source, upper)` building its `std::string result`
/// at `s`. On failure the string is destroyed (as the C++ local is) and
/// false is returned; `s` is then uninitialized again.
///
/// # Safety
/// `s` must be writable for a `std::string`, and `source` readable.
unsafe fn case_map_string(s: *mut u8, source: StringData, upper: bool) -> bool {
    let s = s.cast::<StdString>();
    // SAFETY: same contract. The string is not used after it is destroyed.
    unsafe {
        let result = StdString::construct_resized(s, source.size);
        let ok = case_map_into(source.as_bytes().unwrap_or_default(), upper, result);
        if !ok {
            StdString::destroy(s);
        }
        ok
    }
}

/// `util::Optional<std::string> realm::case_map(StringData source, bool upper)`
///
/// # Safety
/// `out` must be writable for the result, and `source` readable.
#[export_name = "_ZN5realm8case_mapB5cxx11ENS_10StringDataEb"]
pub unsafe extern "C" fn case_map(out: *mut u8, source: StringData, upper: i32) -> *mut u8 {
    // SAFETY: same contract. The C++ builds a local string and move-constructs the
    // optional from it: a heap buffer is handed over, so building it in place
    // allocates the same.
    unsafe {
        let ok = case_map_string(out, source, upper as u8 != 0);
        out.add(L::OptionalStdString_engaged).cast::<bool>().write(ok);
    }
    out
}

/// `std::string realm::case_map(StringData source, bool upper, IgnoreErrorsTag)`
/// — `case_map(source, upper).value_or("")`.
///
/// # Safety
/// `out` must be writable for the result, and `source` readable.
#[export_name = "_ZN5realm8case_mapB5cxx11ENS_10StringDataEbNS_15IgnoreErrorsTagE"]
pub unsafe extern "C" fn case_map_ignore_errors(out: *mut u8, source: StringData, upper: i32, _tag: i32) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        if !case_map_string(out, source, upper as u8 != 0) {
            std_string_from_bytes(out, b"");
        }
    }
    out
}

/// A needle in both cases. The strings have the same length, but if they are malformed
/// UTF-8 they are both empty, and shorter than the needle's size.
#[derive(Clone, Copy)]
struct Needle {
    upper: *const u8,
    lower: *const u8,
}

impl Needle {
    /// `equal_case_fold`.
    ///
    /// # Safety
    /// Both strings must be readable up to the first byte where neither equals
    /// `haystack`, or for its length.
    unsafe fn equals(self, haystack: &[u8]) -> bool {
        // Fast byte-wise pass first...
        for (i, &c) in haystack.iter().enumerate() {
            // SAFETY: same contract. The bytes before `i` were equal.
            if unsafe { *self.lower.add(i) != c && *self.upper.add(i) != c } {
                return false;
            }
        }
        // SAFETY: the loop has read all of it.
        let [upper, lower] =
            [self.upper, self.lower].map(|s| unsafe { core::slice::from_raw_parts(s, haystack.len()) });
        // ...then one whole UTF-8 character at a time.
        let mut i = 0;
        while i != haystack.len() {
            let rest = &haystack[i..];
            match equal_sequence(rest, &lower[i..]).or_else(|| equal_sequence(rest, &upper[i..])) {
                Some(len) => i += len,
                None => return false,
            }
        }
        true
    }
}

/// `bool realm::equal_case_fold(StringData haystack, const char* needle_upper, const char* needle_lower)`
///
/// # Safety
/// `haystack` must be readable, and both needles for its size or up to the first byte
/// where neither equals it.
#[export_name = "_ZN5realm15equal_case_foldENS_10StringDataEPKcS2_"]
pub unsafe extern "C" fn equal_case_fold(
    haystack: StringData,
    needle_upper: *const u8,
    needle_lower: *const u8,
) -> bool {
    let needle = Needle { upper: needle_upper, lower: needle_lower };
    // SAFETY: same contract.
    unsafe { needle.equals(haystack.as_bytes().unwrap_or_default()) }
}

/// `size_t realm::search_case_fold(StringData haystack, const char* needle_upper,
///                                 const char* needle_lower, size_t needle_size)`:
/// the size of `haystack` if it is not found.
///
/// # Safety
/// `haystack` must be readable, and both needles for `needle_size` or up to a NUL that
/// is not in `haystack`.
#[export_name = "_ZN5realm16search_case_foldENS_10StringDataEPKcS2_m"]
pub unsafe extern "C" fn search_case_fold(
    haystack: StringData,
    needle_upper: *const u8,
    needle_lower: *const u8,
    needle_size: usize,
) -> usize {
    let needle = Needle { upper: needle_upper, lower: needle_lower };
    // SAFETY: same contract.
    let bytes = unsafe { haystack.as_bytes() }.unwrap_or_default();
    let candidates = 0..(bytes.len() + 1).saturating_sub(needle_size);
    // SAFETY: same contract.
    let mut found = candidates.filter(|&i| unsafe { needle.equals(&bytes[i..i + needle_size]) });
    found.next().unwrap_or(haystack.size)
}

/// `bool realm::contains_ins(StringData haystack, const char* needle_upper, const char* needle_lower,
///                           size_t needle_size, const std::array<uint8_t, 256>& charmap)`
/// — Boyer-Moore-Horspool with the caller's skip table.
///
/// # Safety
/// `haystack` must be readable, and both needles for `needle_size`.
#[export_name = "_ZN5realm12contains_insENS_10StringDataEPKcS2_mRKSt5arrayIhLm256EE"]
pub unsafe extern "C" fn contains_ins(
    haystack: StringData,
    needle_upper: *const u8,
    needle_lower: *const u8,
    needle_size: usize,
    charmap: &[u8; 256],
) -> bool {
    if needle_size == 0 {
        return haystack.size != 0;
    }
    let needle = Needle { upper: needle_upper, lower: needle_lower };
    let last = needle_size - 1;
    // SAFETY: same contract.
    let (bytes, last_chars) =
        unsafe { (haystack.as_bytes().unwrap_or_default(), [*needle_upper.add(last), *needle_lower.add(last)]) };
    let mut p = last;
    while let Some(&c) = bytes.get(p) {
        // SAFETY: same contract.
        if last_chars.contains(&c) && unsafe { needle.equals(&bytes[p - last..=p]) } {
            return true;
        }
        p += match charmap[c as usize] {
            0 => needle_size,
            skip => skip as usize,
        };
    }
    false
}

/// `bool realm::string_like_ins(StringData text, StringData upper, StringData lower) noexcept`
///
/// # Safety
/// The strings must be readable.
#[export_name = "_ZN5realm15string_like_insENS_10StringDataES0_S0_"]
pub unsafe extern "C" fn string_like_ins3(text: StringData, upper: StringData, lower: StringData) -> bool {
    // SAFETY: same contract.
    let (text, upper, lower) = unsafe { (text.as_bytes(), upper.as_bytes(), lower.as_bytes()) };
    match (text, lower) {
        (Some(text), Some(lower)) => like(text, lower, Some(upper.unwrap_or_default())),
        _ => text.is_none() && lower.is_none(),
    }
}

/// `bool realm::string_like_ins(StringData text, StringData pattern) noexcept`
///
/// # Safety
/// The strings must be readable.
#[export_name = "_ZN5realm15string_like_insENS_10StringDataES0_"]
pub unsafe extern "C" fn string_like_ins2(text: StringData, pattern: StringData) -> bool {
    if text.is_null() || pattern.is_null() {
        return text.is_null() && pattern.is_null();
    }
    let mut upper = StdStringObj::new();
    let mut lower = StdStringObj::new();
    // SAFETY: same contract. The guards have room for the strings, which stay in place.
    unsafe {
        case_map_ignore_errors(upper.ptr(), pattern, 1, 0);
        upper.constructed(std_string_dispose);
        case_map_ignore_errors(lower.ptr(), pattern, 0, 0);
        lower.constructed(std_string_dispose);
        // The C++ passes `c_str()`, so a pattern ends at its first NUL.
        let until_nul = |s: &'static [u8]| s.split(|&c| c == 0).next();
        let text = text.as_bytes().unwrap_or_default();
        like(text, until_nul(s_bytes(lower.ptr())).unwrap_or_default(), until_nul(s_bytes(upper.ptr())))
    }
}
