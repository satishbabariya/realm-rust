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
use crate::libstdcxx::StdString;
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
pub extern "C" fn sequence_length(lead: i32) -> usize {
    LENGTHS[lead as u8 as usize] as usize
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

/// `bool realm::string_like_ins(StringData text, StringData upper, StringData lower) noexcept`
///
/// # Safety
/// The strings must be readable.
pub unsafe extern "C" fn string_like_ins3(text: StringData, upper: StringData, lower: StringData) -> bool {
    // SAFETY: same contract.
    let (text, upper, lower) = unsafe { (text.as_bytes(), upper.as_bytes(), lower.as_bytes()) };
    match (text, lower) {
        (Some(text), Some(lower)) => like(text, lower, Some(upper.unwrap_or_default())),
        _ => text.is_none() && lower.is_none(),
    }
}
/// A text in upper and in lower case, for comparisons that ignore the case. Both have the length of the text.
#[derive(Clone)]
pub(crate) struct Folded {
    upper: Box<[u8]>,
    lower: Box<[u8]>,
}

/// How far to go on in a text for each byte that the end of a [`Folded`] text can be at. It is 0 for the bytes that the text
/// does not have, which is for the length of the text.
pub(crate) type SkipTable = [u8; 256];

impl Folded {
    /// Returns `None` if the text is not valid UTF-8.
    pub(crate) fn new(text: &[u8]) -> Option<Self> {
        let map = |upper| {
            let mut result = vec![0; text.len()].into_boxed_slice();
            case_map_into(text, upper, &mut result).then_some(result)
        };
        Some(Folded { upper: map(true)?, lower: map(false)? })
    }

    /// As [`Self::new`], with zeros for a text that is not valid: C++ has an empty string then, but still reads as many bytes
    /// as the text has.
    pub(crate) fn lossy(text: &[u8]) -> Self {
        let zeros = || vec![0; text.len()].into_boxed_slice();
        Self::new(text).unwrap_or_else(|| Folded { upper: zeros(), lower: zeros() })
    }

    fn len(&self) -> usize {
        self.upper.len()
    }

    /// Only what is before the first NUL.
    pub(crate) fn as_c_strings(&self) -> Self {
        let cut = |text: &[u8]| text.iter().copied().take_while(|&c| c != 0).collect();
        Folded { upper: cut(&self.upper), lower: cut(&self.lower) }
    }

    /// Whether `text`, which must have the same length, is equal.
    pub(crate) fn equals(&self, text: &[u8]) -> bool {
        assert!(text.len() == self.len());
        let needle = Needle { upper: self.upper.as_ptr(), lower: self.lower.as_ptr() };
        // SAFETY: both have as many bytes as the text.
        unsafe { needle.equals(text) }
    }

    pub(crate) fn skip_table(&self) -> SkipTable {
        let mut table = skip_table(&self.upper);
        for (to, from) in table.iter_mut().zip(skip_table(&self.lower)) {
            // The nearest one to the end of the text is the one that counts.
            if *to == 0 || from != 0 && from < *to {
                *to = from;
            }
        }
        table
    }

    /// Whether `text` contains this, by its [`skip_table`](Self::skip_table). Nothing contains an empty text if it is empty too.
    pub(crate) fn is_in_by(&self, text: &[u8], table: &SkipTable) -> bool {
        let Some(last) = self.len().checked_sub(1) else { return !text.is_empty() };
        let ends = [self.upper[last], self.lower[last]];
        find_by(text, self.len(), table, |c, part| ends.contains(&c) && self.equals(part))
    }

    /// Whether `text` matches this as a pattern.
    pub(crate) fn is_like(&self, text: &[u8]) -> bool {
        like(text, &self.upper, Some(&self.lower))
    }
}

/// Goes through the places where a text of `len` bytes can be, by its [`SkipTable`]. `is_match` gets the last byte of the
/// place, and all of it.
fn find_by(text: &[u8], len: usize, table: &SkipTable, is_match: impl Fn(u8, &[u8]) -> bool) -> bool {
    let mut end = len;
    while let Some(part) = text.get(..end) {
        let c = part[end - 1];
        if is_match(c, &part[end - len..]) {
            return true;
        }
        end += match table[usize::from(c)] {
            0 => len,
            skip => usize::from(skip),
        };
    }
    false
}

pub(crate) fn skip_table(text: &[u8]) -> SkipTable {
    let mut table = [0; 256];
    if let Some((_, start)) = text.split_last() {
        for (i, &c) in start.iter().enumerate() {
            table[usize::from(c)] = u8::try_from(start.len() - i).unwrap_or(u8::MAX);
        }
    }
    table
}

/// Whether `text` contains `needle`, by its [`skip_table`].
pub(crate) fn contains_by(text: &[u8], needle: &[u8], table: &SkipTable) -> bool {
    match needle.last() {
        None => true,
        Some(&last) => find_by(text, needle.len(), table, |c, part| c == last && part == needle),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXTS: [&str; 9] = ["", "a", "ab", "aab", "xabaab", "ababac", "xyzxyzab", "Straße", "ÅNGström ångSTRÖM"];

    #[test]
    fn finds_what_a_plain_search_finds() {
        for text in TEXTS {
            for needle in TEXTS.into_iter().chain(["bab", "abac", "zab", "aße", "ström"]) {
                let (text, needle) = (text.as_bytes(), needle.as_bytes());
                let expected = needle.is_empty() || text.windows(needle.len()).any(|part| part == needle);
                assert_eq!(contains_by(text, needle, &skip_table(needle)), expected, "{text:?} {needle:?}");
            }
        }
    }

    #[test]
    fn ignores_the_case() {
        let has = |text: &str, needle: &str| {
            let needle = Folded::new(needle.as_bytes()).unwrap();
            needle.is_in_by(text.as_bytes(), &needle.skip_table())
        };
        assert!(has("xyzAbAbc", "ABab") && has("ångström", "ÅNGSTRÖM") && has("The Lazy Dog", "lazy d"));
        assert!(!has("xyzabbc", "ABab") && !has("ab", "abc"));
    }

    #[test]
    fn text_that_is_not_utf8_has_no_case() {
        assert!(Folded::new(b"a\xff").is_none());
        assert!(!Folded::lossy(b"a\xff").equals(b"a\xff"));
    }
}
