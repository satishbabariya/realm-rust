//! Port of `upstream/src/realm/util/json_parser.cpp`: the
//! `JSONParser::ErrorCategory` (vtable, RTTI, destructors, `name`,
//! `message`), the `JSONParser::error_category` object,
//! `make_error_condition(JSONParser::Error)` and
//! `JSONParser::Event::unescape_string`.
//!
//! `ErrorCategory` is a named class, so its vtable / typeinfo / typeinfo name
//! and D0/D1/D2 are exported (this object is their only emitter).
//! `error_category` is constant-initialized (constexpr `error_category`
//! ctor); the C++ object also registers its destructor with `__cxa_atexit` from
//! `.init_array`. As in misc_ext_errors.rs that exit-time vptr reset is not
//! mirrored: it is unobservable and Rust has no static constructor here.
//!
//! `unescape_string` keeps the oracle's quirks: a surrogate pair combines as
//! `(hi & 0x3ff) << 10 | (lo & 0x3ff)` (no `+ 0x10000`), the hex test is
//! libc `isxdigit` on the sign-extended `char`, an invalid `\u` escape writes
//! `\u` and continues with the following characters as plain text, and a
//! trailing lone backslash is dropped. Its `REALM_ASSERT`s are compiled out.

use core::cell::UnsafeCell;

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    #[link_name = "_ZNSt3_V214error_categoryD2Ev"]
    fn error_category_d2(this: *mut u8);
    #[link_name = "_ZNKSt3_V214error_category10_M_messageB5cxx11Ei"]
    fn error_category_m_message();
    #[link_name = "_ZNKSt3_V214error_category23default_error_conditionEi"]
    fn error_category_default_error_condition();
    #[link_name = "_ZNKSt3_V214error_category10equivalentEiRKSt15error_condition"]
    fn error_category_equivalent_condition();
    #[link_name = "_ZNKSt3_V214error_category10equivalentERKSt10error_codei"]
    fn error_category_equivalent_code();
    #[link_name = "_ZTINSt3_V214error_categoryE"]
    static TYPEINFO_ERROR_CATEGORY: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn isxdigit(c: i32) -> i32;
}

extern "C" {
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
}

const JSON_PARSER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/json_parser.cpp\0");

/// `REALM_UNREACHABLE()` at `line`: `terminate("Unreachable code", __FILE__, line, {})`.
#[cold]
unsafe fn unreachable(line: i64) -> ! {
    let mut empty = [0usize; 2];
    util_terminate(b"Unreachable code\0".as_ptr(), JSON_PARSER_CPP.as_ptr(), line, &mut empty)
}

#[export_name = "_ZTSN5realm4util10JSONParser13ErrorCategoryE"]
pub static TS_ERROR_CATEGORY: [u8; 41] = *b"N5realm4util10JSONParser13ErrorCategoryE\0";

#[export_name = "_ZTIN5realm4util10JSONParser13ErrorCategoryE"]
pub static TI_ERROR_CATEGORY: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_ERROR_CATEGORY.as_ptr()),
    Slot(&raw const TYPEINFO_ERROR_CATEGORY),
];

/// offset-to-top, typeinfo, D1, D0, `name`, `_M_message` (inherited),
/// `message`, `default_error_condition`, both `equivalent`s (inherited).
#[export_name = "_ZTVN5realm4util10JSONParser13ErrorCategoryE"]
pub static ERROR_CATEGORY_VTABLE: [Slot; 10] = [
    Slot(core::ptr::null()),
    Slot(TI_ERROR_CATEGORY.as_ptr().cast()),
    Slot(error_category_d1 as *const u8),
    Slot(error_category_d0 as *const u8),
    Slot(error_category_name as *const u8),
    Slot(error_category_m_message as *const u8),
    Slot(error_category_message as *const u8),
    Slot(error_category_default_error_condition as *const u8),
    Slot(error_category_equivalent_condition as *const u8),
    Slot(error_category_equivalent_code as *const u8),
];

/// `JSONParser::error_category`: one vptr, set at compile time.
#[repr(transparent)]
pub struct Category(UnsafeCell<*const u8>);
unsafe impl Sync for Category {}

#[export_name = "_ZN5realm4util10JSONParser14error_categoryE"]
pub static ERROR_CATEGORY: Category =
    Category(UnsafeCell::new((&raw const ERROR_CATEGORY_VTABLE).cast::<u8>().wrapping_add(16)));

#[export_name = "_ZNK5realm4util10JSONParser13ErrorCategory4nameEv"]
pub unsafe extern "C" fn error_category_name(_this: *const u8) -> *const u8 {
    b"realm::util::JSONParser::ErrorCategory\0".as_ptr()
}

/// D1 (= D2): reset the vptr, then `~error_category`.
#[export_name = "_ZN5realm4util10JSONParser13ErrorCategoryD1Ev"]
pub unsafe extern "C" fn error_category_d1(this: *mut u8) {
    *(this as *mut *const u8) = (&raw const ERROR_CATEGORY_VTABLE).cast::<u8>().wrapping_add(16);
    error_category_d2(this);
}

#[export_name = "_ZN5realm4util10JSONParser13ErrorCategoryD2Ev"]
pub unsafe extern "C" fn error_category_d2_export(this: *mut u8) {
    error_category_d1(this)
}

/// D0: D1, then `operator delete(this, 8)`.
#[export_name = "_ZN5realm4util10JSONParser13ErrorCategoryD0Ev"]
pub unsafe extern "C" fn error_category_d0(this: *mut u8) {
    error_category_d1(this);
    operator_delete(this, 8);
}

/// `std::string message(int) const` (sret); other values are unreachable.
#[export_name = "_ZNK5realm4util10JSONParser13ErrorCategory7messageB5cxx11Ei"]
pub unsafe extern "C-unwind" fn error_category_message(ret: *mut u8, _this: *const u8, ec: i32) -> *mut u8 {
    let text: &[u8] = match ec {
        1 => b"unexpected token",
        2 => b"unexpected end of stream",
        _ => unreachable(68),
    };
    crate::unicode::std_string_from_bytes(ret, text);
    ret
}

/// `std::error_condition` returned in RAX (value) / RDX (category).
#[repr(C)]
pub struct ErrorCondition {
    value: i32,
    category: *const u8,
}

#[export_name = "_ZN5realm4util20make_error_conditionENS0_10JSONParser5ErrorE"]
pub unsafe extern "C" fn make_error_condition(e: i32) -> ErrorCondition {
    ErrorCondition { value: e, category: ERROR_CATEGORY.0.get() as *const u8 }
}

/// `StringData` returned in RAX (data) / RDX (size).
#[repr(C)]
pub struct StringDataRet {
    data: *const u8,
    size: usize,
}

const EVENT_RANGE_DATA: usize = 8;
const EVENT_RANGE_SIZE: usize = 16;

unsafe fn hexdigit_to_int(digit: i32) -> u32 {
    if (b'0' as i32..=b'9' as i32).contains(&digit) {
        return (digit - b'0' as i32) as u32;
    }
    if (b'a' as i32..=b'f' as i32).contains(&digit) {
        return (10 + (digit - b'a' as i32)) as u32;
    }
    if (b'A' as i32..=b'F' as i32).contains(&digit) {
        return (10 + (digit - b'A' as i32)) as u32;
    }
    unreachable(14)
}

/// `std::isxdigit(char)`: the char is sign-extended to int.
#[inline]
unsafe fn is_xdigit(c: u8) -> bool {
    isxdigit(c as i8 as i32) != 0
}

unsafe fn all_xdigit(u: *const u8) -> bool {
    (0..4).all(|k| is_xdigit(*u.add(k)))
}

unsafe fn hex4(u: *const u8) -> u32 {
    let mut v: u32 = 0;
    for x in 0..4 {
        v = v.wrapping_mul(16);
        v = v.wrapping_add(hexdigit_to_int(*u.add(x) as i8 as i32));
    }
    v
}

/// Writes `utf32` as 1..6 bytes (pre-RFC 3629 UTF-8). The C++
/// `REALM_ASSERT_EX(utf32 <= 0x7fffffff)` is compiled out.
unsafe fn convert_utf32_to_utf8(utf32: u32, p: *mut u8) -> usize {
    if utf32 <= 0x7f {
        *p = utf32 as u8;
        return 1;
    }
    let n: usize = if utf32 <= 0x07ff {
        2
    } else if utf32 <= 0xffff {
        3
    } else if utf32 <= 0x1fffff {
        4
    } else if utf32 <= 0x3ffffff {
        5
    } else {
        6
    };
    let mut x = utf32;
    for i in 1..n {
        *p.add(n - i) = (0x80 | (x & 0x3f)) as u8;
        x >>= 6;
    }
    // (0xfc << (6 - n)) | x, truncated to char.
    *p = ((0xfcu32 << (6 - n)) | x) as u8;
    n
}

#[export_name = "_ZNK5realm4util10JSONParser5Event15unescape_stringEPc"]
pub unsafe extern "C" fn unescape_string(this: *const u8, buffer: *mut u8) -> StringDataRet {
    // escaped_string_value(): StringData(range.data() + 1, range.size() - 2).
    let data = (*(this.add(EVENT_RANGE_DATA) as *const *const u8)).wrapping_add(1);
    let size = (*(this.add(EVENT_RANGE_SIZE) as *const usize)).wrapping_sub(2);
    let mut i = 0usize;
    let mut o = 0usize;
    let mut escape = false;
    let put = |o: &mut usize, c: u8| {
        *buffer.add(*o) = c;
        *o += 1;
    };
    while i < size {
        let c = *data.add(i);
        if escape {
            match c {
                b'"' => put(&mut o, b'"'),
                b'\\' => put(&mut o, b'\\'),
                b'/' => put(&mut o, b'/'),
                b'b' => put(&mut o, 0x08),
                b'f' => put(&mut o, 0x0c),
                b'n' => put(&mut o, b'\n'),
                b'r' => put(&mut o, b'\r'),
                b't' => put(&mut o, b'\t'),
                b'u' => 'u: {
                    if i + 4 < size {
                        let u = data.add(i + 1);
                        if all_xdigit(u) {
                            let cp = hex4(u);
                            if (0xd800..=0xdbff).contains(&cp) {
                                // Surrogate UTF-16
                                let mut utf32 = (cp & 0x3ff) << 10;
                                let u = data.add(i + 5);
                                if i + 10 < size && *u == b'\\' && *u.add(1) == b'u' {
                                    let u = u.add(2);
                                    if all_xdigit(u) {
                                        let cp2 = hex4(u);
                                        if (0xdc00..=0xdfff).contains(&cp2) {
                                            utf32 |= cp2 & 0x3ff;
                                            i += 10;
                                            o += convert_utf32_to_utf8(utf32, buffer.add(o));
                                            break 'u;
                                        }
                                    }
                                }
                            } else if (0xdc00..=0xdfff).contains(&cp) {
                                // Low surrogate without high surrogate.
                            } else {
                                i += 4;
                                o += convert_utf32_to_utf8(cp, buffer.add(o));
                                break 'u;
                            }
                        }
                    }
                    // Invalid Unicode hex sequence, so don't unescape.
                    put(&mut o, b'\\');
                    put(&mut o, b'u');
                }
                _ => {
                    put(&mut o, b'\\');
                    put(&mut o, c);
                }
            }
            escape = false;
        } else if c == b'\\' {
            escape = true;
        } else {
            put(&mut o, c);
        }
        i += 1;
    }
    StringDataRet { data: buffer, size: o }
}
