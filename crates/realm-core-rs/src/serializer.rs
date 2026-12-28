//! Port of `realm/util/serializer.cpp`: the text forms used by query
//! descriptions (`util::serializer::print_value<T>`, the
//! `SerialisationState` column/variable naming helpers) and
//! `Timestamp::to_string(std::array<char, 32>&)`.
//!
//! Nothing here reaches the file, but `Mixed::to_string` and the replication
//! log text are built from `print_value`, and the heap is shared with the
//! code that does (JOURNAL: oracle heap leak). So every `std::string` is
//! grown the way the inlined libstdc++ code grows it. Where the C++ inlines a
//! libstdc++ member (`reserve`, `append`, `insert`, `push_back`), the
//! out-of-line member of the same `basic_string<char>` instantiation is
//! called: both run `_M_create`'s capacity rule, so the allocation sizes and
//! their order match. Temporaries that the C++ only moves between are built
//! in place: a move never allocates or frees.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::offset_of;
use core::sync::atomic::{AtomicPtr, Ordering};
use std::io::Write;

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, with_object, with_string, StdStringObj};
use crate::geospatial::geospatial_to_string;
use crate::group::handle::Group;
use crate::libstdcxx::{StdString, StdVec};
use crate::mixed::ostream_mixed;
use crate::object_id::ObjectIdV;
use crate::query_expression::link_map::link_map_description;
use crate::query_value::TypeOfValue;
use crate::table::columns::{get_opposite_column, get_opposite_table};
use crate::table::objects::{find_backlink_origin, get_class_name, get_name};
use crate::table::{Table, COLKEY_NULL};
use crate::throw::{throw, Class};
use crate::to_string::{format, ostringstream_str_of, stringstream_str_of_outlined, string_printable, OStream};
use crate::types::{ObjLink, Printable, TableRef, Timestamp};
use crate::uuid::UuidV;

pub use crate::array_string_short::StringData;
pub(crate) use crate::obj::get_any as obj_get_any;

// --- std::string at a raw pointer -------------------------------------------------

/// The string at `s`.
///
/// # Safety
/// `s` must be a constructed `std::string` that nothing else uses during `'a`.
unsafe fn string_mut<'a>(s: *mut u8) -> &'a mut StdString {
    // SAFETY: same contract.
    unsafe { &mut *s.cast() }
}

/// `data()`
///
/// # Safety
/// `s` must be a constructed `std::string`.
#[inline]
pub(crate) unsafe fn s_ptr(s: *const u8) -> *mut u8 {
    // SAFETY: same contract. The pointer is the first field.
    unsafe { s.add(L::StdString_ptr).cast::<*mut u8>().read() }
}

/// `size()`
///
/// # Safety
/// `s` must be a constructed `std::string`.
#[inline]
pub(crate) unsafe fn s_len(s: *const u8) -> usize {
    // SAFETY: same contract.
    unsafe { s_bytes(s).len() }
}

/// The characters.
///
/// # Safety
/// `s` must be a constructed `std::string` that does not change during `'a`.
#[inline]
pub(crate) unsafe fn s_bytes<'a>(s: *const u8) -> &'a [u8] {
    // SAFETY: same contract.
    unsafe { (*s.cast::<StdString>()).as_bytes() }
}

/// `std::string s;` / `std::string s("")`: empty, local buffer.
///
/// # Safety
/// `s` must be writable. The string must stay in place.
pub(crate) unsafe fn s_init_empty(s: *mut u8) {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(s.cast(), b"") }
}

/// `std::string(std::string&& src)` into the uninitialized `dst`.
///
/// # Safety
/// As for [`StdString::move_construct`].
pub(crate) unsafe fn s_move_construct(dst: *mut u8, src: *mut u8) {
    // SAFETY: same contract.
    unsafe { StdString::move_construct(dst.cast(), src.cast()) }
}

/// `dst = std::move(src)`.
///
/// # Safety
/// Both must be constructed strings, and not the same one.
pub(crate) unsafe fn s_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: same contract.
    unsafe { string_mut(dst).move_assign(string_mut(src)) }
}

/// `capacity()`.
///
/// # Safety
/// `s` must be a constructed `std::string`.
pub(crate) unsafe fn s_cap(s: *const u8) -> usize {
    // SAFETY: same contract.
    unsafe { (*s.cast::<StdString>()).capacity() }
}

/// `_M_set_length(n)`.
///
/// # Safety
/// As for [`StdString::set_len`]. `s` must be a constructed `std::string`.
pub(crate) unsafe fn s_set_len(s: *mut u8, n: usize) {
    // SAFETY: same contract.
    unsafe { string_mut(s).set_len(n) }
}

/// `reserve(n)`
///
/// # Safety
/// `s` must be a constructed `std::string`.
pub(crate) unsafe fn string_reserve(s: *mut u8, n: usize) {
    // SAFETY: same contract.
    unsafe { string_mut(s) }.reserve(n)
}

/// `append(bytes)`
///
/// # Safety
/// `s` must be a constructed `std::string`, and `bytes` not a part of it.
pub(crate) unsafe fn s_append(s: *mut u8, bytes: &[u8]) {
    // SAFETY: same contract.
    unsafe { string_mut(s) }.append(bytes)
}

/// `resize(n, c)`
///
/// # Safety
/// `s` must be a constructed `std::string`.
pub(crate) unsafe fn string_resize(s: *mut u8, n: usize, c: u8) {
    // SAFETY: same contract.
    unsafe { string_mut(s) }.resize(n, c)
}

/// `push_back(c)`
///
/// # Safety
/// `s` must be a constructed `std::string`.
pub(crate) unsafe fn string_push_back(s: *mut u8, c: u8) {
    // SAFETY: same contract.
    unsafe { string_mut(s) }.push(c)
}

/// `insert(0, src)`
///
/// # Safety
/// `s` must be a constructed `std::string`, and `src` not a part of it.
pub(crate) unsafe fn s_prepend(s: *mut u8, src: &[u8]) {
    // SAFETY: same contract.
    unsafe { string_mut(s) }.prepend(src)
}

/// `assign(src, n)` / `operator=(string_view)`
///
/// # Safety
/// `s` must be a constructed `std::string`, and `src` not a part of it.
pub(crate) unsafe fn s_assign(s: *mut u8, src: &[u8]) {
    // SAFETY: same contract.
    unsafe { string_mut(s) }.assign(src)
}

/// Copy assignment `s = other`.
///
/// # Safety
/// `s` must be a constructed `std::string`, and `src` not a part of it.
pub(crate) unsafe fn s_copy_assign(s: *mut u8, src: &[u8]) {
    // SAFETY: same contract.
    unsafe { string_mut(s) }.assign(src)
}

/// Constructs a copy of `text` at `ret`, and returns that.
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
unsafe fn return_text(ret: *mut u8, text: &[u8]) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { StdString::construct_from(ret.cast(), text) }; // Throws
    ret
}

/// Lets `build` change an empty local string, and then moves that to `ret`.
///
/// # Safety
/// As for [`return_text`].
unsafe fn return_built(ret: *mut u8, build: impl FnOnce(&mut StdString)) -> *mut u8 {
    with_string(b"", |text| {
        build(text); // Throws
        // SAFETY: same contract. Both strings stay in place.
        unsafe { StdString::move_construct(ret.cast(), text) }
    });
    ret
}

/// Runs `f` with the string that `build` returns.
///
/// # Safety
/// `build` must construct a `std::string` at its argument.
unsafe fn with_result<R>(build: impl FnOnce(*mut u8), f: impl FnOnce(&StdString) -> R) -> R {
    // SAFETY: same contract.
    unsafe { with_object(|text: *mut StdString| build(text.cast()), |text| StdString::destroy(text), f) } // Throws
}

// --- Timestamp::to_string ------------------------------------------------------

/// `julian_to_date` (Fliegel & Van Flandern), in its `uint64_t` arithmetic.
fn julian_to_date(jd: i32) -> (i32, i32, i32) {
    let mut l = (jd.wrapping_add(68569)) as i64 as u64;
    let n = l.wrapping_mul(4) / 146097;
    l = l.wrapping_sub(n.wrapping_mul(146097).wrapping_add(3) / 4);
    let i = l.wrapping_add(1).wrapping_mul(4000) / 1461001;
    l = l.wrapping_sub(i.wrapping_mul(1461) / 4).wrapping_add(31);
    let j = l.wrapping_mul(80) / 2447;
    let d = l.wrapping_sub(j.wrapping_mul(2447) / 80) as i32;
    l = j / 11;
    let m = j.wrapping_add(2).wrapping_sub(l.wrapping_mul(12)) as i32;
    let y = n.wrapping_sub(49).wrapping_mul(100).wrapping_add(i).wrapping_add(l) as i32;
    (y, m, d)
}

/// Writes a date and time in pieces.
struct DateText<'a> {
    buffer: &'a mut [u8; 32],
    len: usize,
}

impl DateText<'_> {
    fn put(&mut self, c: u8) {
        self.buffer[self.len] = c;
        self.len += 1;
    }

    /// `out_dec`: `width` decimal digits of `val` (the low ones), with the
    /// `(val * 6554) >> 16` division by ten.
    fn digits(&mut self, mut val: u32, width: usize) {
        for digit in self.buffer[self.len..][..width].iter_mut().rev() {
            let div10 = val.wrapping_mul(6554) >> 16;
            *digit = (val.wrapping_sub(div10.wrapping_mul(10)) as u8).wrapping_add(b'0');
            val = div10;
        }
        self.len += width;
    }
}

/// `Timestamp::to_string(buffer)`
pub(crate) fn timestamp_text<'a>(timestamp: &Timestamp, buffer: &'a mut [u8; 32]) -> &'a CStr {
    const DAY: i64 = 24 * 60 * 60;
    const EPOCH_JULIAN_DAYS: i64 = 2440588;
    if timestamp.is_null {
        return c"null";
    }
    let (mut seconds, mut nano) = (timestamp.seconds, timestamp.nanoseconds);
    if nano < 0 {
        nano += 1_000_000_000;
        seconds = seconds.wrapping_sub(1);
    }
    let days = seconds.div_euclid(DAY);
    let julian_days = days.wrapping_add(EPOCH_JULIAN_DAYS) as i32;
    let seconds_in_day = seconds.rem_euclid(DAY) as u32;
    let (year, month, day) = julian_to_date(julian_days);

    *buffer = [0; 32];
    let mut text = DateText { buffer, len: 0 };
    if year < 0 {
        text.put(b'-');
    }
    text.digits(year.unsigned_abs(), 4);
    text.put(b'-');
    text.digits(month as u32, 2);
    text.put(b'-');
    text.digits(day as u32, 2);
    text.put(b' ');
    text.digits(seconds_in_day / 3600, 2);
    text.put(b':');
    text.digits(seconds_in_day / 60 % 60, 2);
    text.put(b':');
    text.digits(seconds_in_day % 60, 2);
    let DateText { buffer, len } = text;
    if nano != 0 {
        // The last byte stays zero, as with `snprintf`. A fraction that does not fit is cut off.
        let _ = write!(&mut buffer[len..31], ".{nano:09}");
    }
    CStr::from_bytes_until_nul(buffer).unwrap_or_default()
}

/// `const char* Timestamp::to_string(std::array<char, 32>& buffer) const`
#[export_name = "_ZNK5realm9Timestamp9to_stringERSt5arrayIcLm32EE"]
pub extern "C" fn timestamp_to_string(this: &Timestamp, buffer: &mut [u8; 32]) -> *const u8 {
    timestamp_text(this, buffer).as_ptr().cast()
}

// --- print_value ---------------------------------------------------------------

/// `print_value<BinaryData>`
///
/// # Safety
/// As for [`print_value_string`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_10BinaryDataEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_binary(ret: *mut u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: same contract. The format uses one value.
    unsafe {
        if data.is_null() {
            return return_text(ret, b"NULL");
        }
        let print = |text| {
            print_value_string(text, data, size); // Throws
        };
        with_result(print, |text| {
            let values = [text_printable(text)];
            format(ret, c"binary(%1)".as_ptr().cast(), values.as_ptr(), values.len()) // Throws
        })
    }
}

/// `print_value<bool>`
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueIbEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C" fn print_value_bool(ret: *mut u8, b: i32) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { return_text(ret, if b as u8 != 0 { b"true" } else { b"false" }) }
}

/// `print_with_nan_check<T>`: `"nan"` / `"-nan"`, else a `std::stringstream`
/// with `setprecision(max_digits10)` (9 for float, 17 for double).
///
/// # Safety
/// As for [`return_text`].
unsafe fn print_with_nan_check(ret: *mut u8, val: f64, precision: i64) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        if val.is_nan() {
            return return_text(ret, if val.is_sign_negative() { b"-nan" } else { b"nan" });
        }
        stringstream_str_of_outlined(ret.cast(), |out| {
            out.ios().set_precision(precision);
            out.double(val); // Throws
        });
    }
    ret
}

/// `print_value<float>`
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueIfEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_float(ret: *mut u8, val: f32) -> *mut u8 {
    // SAFETY: same contract. A NaN keeps its sign when it is made a double.
    unsafe { print_with_nan_check(ret, f64::from(val), 9) } // Throws
}

/// `print_value<double>`
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueIdEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_double(ret: *mut u8, val: f64) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { print_with_nan_check(ret, val, 17) } // Throws
}

/// `print_value<realm::null>`
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_4nullEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C" fn print_value_null(ret: *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { return_text(ret, b"NULL") }
}

/// The function-local `static const std::string whitelist` of
/// `contains_invalids`: constructed (`operator new(31)`) on the first call and
/// destroyed at exit, as the guarded C++ static is. Only its block matters.
fn whitelist() -> &'static [u8] {
    const TEXT: &[u8] = b" {|}~:;<=>?@!#$%&()*+,-./[]^_`";
    static BLOCK: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
    static INIT: std::sync::Once = std::sync::Once::new();
    // SAFETY: `atexit` has this signature, and takes any function.
    unsafe extern "C" {
        safe fn atexit(f: extern "C" fn()) -> i32;
    }
    extern "C" fn free() {
        let block = BLOCK.swap(core::ptr::null_mut(), Ordering::AcqRel);
        if !block.is_null() {
            // SAFETY: the block is from `operator new` with this size, and is taken once.
            unsafe { operator_delete(block, TEXT.len() + 1) };
        }
    }
    INIT.call_once(|| {
        // SAFETY: any size can be asked for.
        BLOCK.store(unsafe { operator_new(TEXT.len() + 1) }, Ordering::Release);
        atexit(free);
    });
    TEXT
}

/// `static bool contains_invalids(StringData)`
fn contains_invalids(data: &[u8]) -> bool {
    let whitelist = whitelist();
    let mut rest = data.iter();
    while let Some(&c) = rest.next() {
        let len = crate::unicode::sequence_length(i32::from(c as i8));
        let is_valid = if len == 1 {
            crate::uri::isalnum(i32::from(c)) != 0 || whitelist.contains(&c)
        } else {
            (1..len).all(|_| rest.next().is_some_and(|c| c & 0x80 != 0))
        };
        if !is_valid {
            return true;
        }
    }
    false
}

/// `print_value<StringData>`: `"text"`, or `B64"..."` when the text holds
/// anything outside alphanumerics, the whitelist and well-formed UTF-8.
///
/// # Safety
/// `data` must be null or readable for `size` bytes. Else as for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_10StringDataEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_string(ret: *mut u8, data: *const u8, size: usize) -> *mut u8 {
    // SAFETY: same contract.
    let Some(bytes) = (unsafe { StringData { data, size }.as_bytes() }) else {
        // SAFETY: same contract.
        return unsafe { return_text(ret, b"NULL") };
    };
    let print = |out: &mut StdString| {
        if !contains_invalids(bytes) {
            out.reserve(size + 2);
            out.push(b'"');
            out.append(bytes);
            out.push(b'"');
            return;
        }
        let encode = |text: *mut u8| {
            // SAFETY: the storage is that of a local string.
            let text = unsafe { StdString::construct_resized(text.cast(), 4 * size.div_ceil(3)) };
            crate::base64::encode(bytes, text);
        };
        // SAFETY: `encode` constructs a string.
        unsafe {
            with_result(encode, |encoded| {
                with_string(b"", |quoted| {
                    quoted.reserve(4 + encoded.as_bytes().len());
                    quoted.append(b"B64\"");
                    quoted.append(encoded.as_bytes());
                    quoted.append(b"\"");
                    out.move_assign(quoted);
                });
            });
        }
    };
    // SAFETY: same contract.
    unsafe { return_built(ret, print) } // Throws
}

/// `print_value<Timestamp>`: `"NULL"` or `T<seconds>:<nanoseconds>`. The words are those of the
/// `Timestamp`.
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_9TimestampEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_timestamp(ret: *mut u8, w0: u64, w1: u64) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        if (w1 >> 32) as u8 != 0 {
            return return_text(ret, b"NULL");
        }
        stringstream_str_of_outlined(ret.cast(), |out| {
            out.write(b"T").long(w0 as i64).write(b":").int(w1 as i32); // Throws
        });
    }
    ret
}

/// `prefix + print() + suffix`
///
/// # Safety
/// `print` must construct a `std::string` at `ret`, which must stay in place.
unsafe fn print_between(ret: *mut u8, prefix: &[u8], print: impl FnOnce(), suffix: &[u8]) -> *mut u8 {
    print(); // Throws
    // SAFETY: same contract.
    let text = unsafe { string_mut(ret) };
    text.prepend(prefix);
    text.append(suffix);
    ret
}

/// `print_value<ObjectId>`: `"oid(" + oid.to_string() + ")"`. The words are those of the
/// `ObjectId`.
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_8ObjectIdEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_object_id(ret: *mut u8, w0: u64, w1: u64) -> *mut u8 {
    let words = [w0.to_ne_bytes(), w1.to_ne_bytes()];
    let id = ObjectIdV { bytes: core::array::from_fn(|i| words.as_flattened()[i]) };
    let print = || {
        // SAFETY: same contract.
        unsafe { crate::object_id::to_string(ret, &id) };
    };
    // SAFETY: same contract. `print` constructs the string.
    unsafe { print_between(ret, b"oid(", print, b")") }
}

/// `print_value<ObjKey>`: `"NULL"` or `O<value>`, through a `std::stringstream`.
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_6ObjKeyEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_obj_key(ret: *mut u8, key: i64) -> *mut u8 {
    let print = |out: &mut OStream| {
        if key == L::ObjKey_null_value {
            out.write(b"NULL"); // Throws
        } else {
            out.write(b"O").long(key); // Throws
        }
    };
    // SAFETY: same contract.
    unsafe { stringstream_str_of_outlined(ret.cast(), print) }; // Throws
    ret
}

/// `print_value(ObjLink, Group*)`: `"NULL"`; `obj("<table>",<pk>)` when the
/// target table has a primary key and the object exists; else `L<table>:<key>`.
///
/// # Safety
/// `group` must be null or a live `Group`. Else as for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueB5cxx11ENS_7ObjLinkEPNS_5GroupE"]
pub unsafe extern "C-unwind" fn print_value_obj_link(
    ret: *mut u8,
    obj_key: i64,
    table_key: u64,
    group: *mut u8,
) -> *mut u8 {
    let link = ObjLink::new(obj_key, table_key as u32);
    // SAFETY: same contract.
    unsafe {
        if !link.truthy() {
            return return_text(ret, b"NULL");
        }
        let table = Group::from_ptr(group).map(|group| group.attached_table(link.table)); // Throws
        let with_key = table.filter(|table| table.primary_key_col() != COLKEY_NULL);
        if let Some((table, object)) = with_key.and_then(|table| Some((table, table.clusters.find(link.key)?))) {
            let primary_key = object.value(table.primary_key_col()); // Throws
            ostringstream_str_of(ret.cast(), |out| {
                out.write(b"obj("); // Throws
                let name = get_name(table);
                let print = |text| {
                    print_value_string(text, name.data, name.size); // Throws
                };
                with_result(print, |name| {
                    out.write(name.as_bytes()).write(b","); // Throws
                    ostream_mixed(out.as_mut_ptr(), &primary_key); // Throws
                    out.put(b')'); // Throws
                });
            });
        } else {
            stringstream_str_of_outlined(ret.cast(), |out| {
                out.write(b"L").ulong(u64::from(link.table)).write(b":").long(link.key); // Throws
            });
        }
    }
    ret
}

/// `throw StaleAccessor("Stale transaction")`
#[cold]
pub(crate) fn throw_stale_accessor() -> ! {
    throw(Class::StaleAccessor, crate::error_codes::code::StaleAccessor, b"Stale transaction")
}

/// `print_value<UUID>`: `"uuid(" + uuid.to_string() + ")"`. The words are those of the `UUID`.
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_4UUIDEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_uuid(ret: *mut u8, w0: u64, w1: u64) -> *mut u8 {
    let words = [w0.to_ne_bytes(), w1.to_ne_bytes()];
    let uuid = UuidV { bytes: core::array::from_fn(|i| words.as_flattened()[i]) };
    let print = || {
        // SAFETY: same contract.
        unsafe { crate::uuid::to_string(ret, &uuid) };
    };
    // SAFETY: same contract. `print` constructs the string.
    unsafe { print_between(ret, b"uuid(", print, b")") }
}

/// `print_value<TypeOfValue>`: `'"' + type.to_string() + '"'`.
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueINS_11TypeOfValueEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_type_of_value(ret: *mut u8, attributes: i64) -> *mut u8 {
    let print = || {
        // SAFETY: same contract.
        unsafe { crate::query_value::to_string(ret, &TypeOfValue { m_attributes: attributes }) };
    };
    // SAFETY: same contract. `print` constructs the string.
    unsafe { print_between(ret, b"\"", print, b"\"") }
}

/// `print_value<const Geospatial&>`: `geo.to_string()`.
///
/// # Safety
/// `geo` must be a live `Geospatial`. Else as for [`return_text`].
#[export_name = "_ZN5realm4util10serializer11print_valueIRKNS_10GeospatialEEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
pub unsafe extern "C-unwind" fn print_value_geospatial(ret: *mut u8, geo: *const u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { geospatial_to_string(ret.cast(), &*geo.cast()) }; // Throws
    ret
}

// --- SerialisationState ---------------------------------------------------------

/// `realm::util::serializer::SerialisationState`
#[repr(C)]
pub struct SerialisationState {
    subquery_prefix_list: StdVec<StdString>,
    group: *mut u8,
}
const _: () = {
    assert!(offset_of!(SerialisationState, subquery_prefix_list) == L::SerialisationState_subquery_prefix_list);
    assert!(offset_of!(SerialisationState, group) == L::SerialisationState_group);
};

impl SerialisationState {
    /// # Safety
    /// `this` must be a live `SerialisationState` that does not change during `'a`.
    unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// Appends the name of a column.
    ///
    /// # Safety
    /// The table must be alive.
    unsafe fn append_column_name(&self, text: &mut StdString, table: &Table, col_key: i64) {
        // SAFETY: same contract.
        let build = |name: *mut u8| unsafe { self.column_name(name, table, col_key) }; // Throws
        // SAFETY: the function constructs the string.
        unsafe { with_result(build, |name| text.append(name.as_bytes())) }; // Throws
    }

    /// `get_column_name(table, col_key)`
    ///
    /// # Safety
    /// As for [`return_text`].
    unsafe fn column_name(&self, ret: *mut u8, table: &Table, col_key: i64) {
        // SAFETY: same contract. An origin is a table of the same group. The format uses two values.
        unsafe {
            if crate::obj::col_type(col_key) == u64::from(L::ColType_BackLink) {
                let origin = find_backlink_origin(table, col_key); // Throws
                let (origin, origin_col) = origin.get().expect("a backlink column has an origin");
                let origin = Table::from_ref(&origin); // Throws
                let class_name = get_class_name(origin);
                let build = |name: *mut u8| self.column_name(name, origin, origin_col); // Throws
                with_result(build, |name| {
                    let values = [string_printable(class_name), text_printable(name)];
                    format(ret, c"@links.%1.%2".as_ptr().cast(), values.as_ptr(), values.len()); // Throws
                });
            } else if col_key == COLKEY_NULL {
                return_text(ret, b"");
            } else {
                let name = table.column_name(col_key);
                with_string(name.as_bytes().unwrap_or_default(), |name| {
                    escape_whitespace(name);
                    StdString::move_construct(ret.cast(), name);
                });
            }
        }
    }
}

/// `Printable(const std::string&)`: a view of the string.
fn text_printable(text: &StdString) -> Printable {
    Printable::bytes(text.as_bytes())
}

/// Puts a backslash before every whitespace character. Tab, CR and LF also become `t`, `r`, `n`.
fn escape_whitespace(text: &mut StdString) {
    let mut from = 0;
    let is_space = |c: &u8| matches!(c, b' ' | b'\t' | b'\r' | b'\n');
    while let Some(found) = text.as_bytes().iter().skip(from).position(is_space) {
        let pos = from + found;
        let c = &mut text.as_bytes_mut()[pos];
        *c = match *c {
            b'\t' => b't',
            b'\r' => b'r',
            b'\n' => b'n',
            space => space,
        };
        insert_backslash(text, pos);
        from = pos + 2;
    }
}

/// `text = text.substr(0, pos) + "\\" + text.substr(pos)`. GCC evaluates the right operand of
/// the outer `+` first; the allocation log shows it (`+tail +head +grow`).
fn insert_backslash(text: &mut StdString, pos: usize) {
    let (mut tail, mut head, mut joined) = (StdStringObj::new(), StdStringObj::new(), StdStringObj::new());
    let (before, after) = text.as_bytes().split_at(pos);
    // SAFETY: the guards have room for the strings, and stay in place.
    unsafe {
        tail.construct(|tail| StdString::construct_from(tail.cast(), after));
        head.construct(|head| StdString::construct_from(head.cast(), before));
        head.string().append(b"\\");
        // operator+(string&&, string&&): insert into the rhs when only it has room.
        let (head, tail) = (head.string(), tail.string());
        let size = head.as_bytes().len() + tail.as_bytes().len();
        let source = if size > head.capacity() && size <= tail.capacity() {
            tail.prepend(head.as_bytes());
            tail
        } else {
            head.append(tail.as_bytes());
            head
        };
        joined.construct(|joined| StdString::move_construct(joined.cast(), source));
    }
    text.move_assign(joined.string());
}

/// `std::string SerialisationState::get_variable_name(ConstTableRef)`: the
/// first of `$x, $y, $z, $a, ..., $w, $xx, ...` that is neither a prefix in
/// use nor a column name.
///
/// # Safety
/// `this` must be a live `SerialisationState`, and `table` a table whose memory is still there.
/// Else as for [`return_text`].
#[export_name = "_ZN5realm4util10serializer18SerialisationState17get_variable_nameB5cxx11ENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn get_variable_name(ret: *mut u8, this: *mut u8, table: TableRef) -> *mut u8 {
    const START: u8 = b'x';
    // SAFETY: same contract.
    let state = unsafe { SerialisationState::from_ptr(this) };
    let is_taken = |name: &[u8]| {
        let is_prefix = state.subquery_prefix_list.as_slice().iter().any(|prefix| prefix.as_bytes() == name);
        is_prefix || {
            // SAFETY: same contract.
            let table = unsafe { Table::from_ref(&table) }; // Throws
            table.column_key(StringData { data: name.as_ptr(), size: name.len() }) != COLKEY_NULL
        }
    };
    with_string(b"$", |prefix| {
        let mut last = START;
        loop {
            let is_free = with_string(prefix.as_bytes(), |guess| {
                guess.push(last);
                let is_free = !is_taken(guess.as_bytes()); // Throws
                if is_free {
                    // SAFETY: same contract. Both strings stay in place.
                    unsafe { StdString::move_construct(ret.cast(), guess) };
                }
                is_free
            });
            if is_free {
                break;
            }
            last = if last == b'z' { b'a' } else { last + 1 };
            if last == START {
                prefix.push(last);
            }
        }
    });
    ret
}

/// `std::string SerialisationState::get_column_name(ConstTableRef, ColKey)`:
/// a backlink column is `@links.<origin class>.<origin column>`; otherwise the
/// column name with its whitespace escaped.
///
/// # Safety
/// As for [`get_variable_name`].
#[export_name = "_ZN5realm4util10serializer18SerialisationState15get_column_nameB5cxx11ENS_13ConstTableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_column_name(
    ret: *mut u8,
    this: *mut u8,
    table: TableRef,
    col_key: i64,
) -> *mut u8 {
    // SAFETY: same contract. Without a column, the table is not used.
    unsafe {
        if col_key == COLKEY_NULL {
            return return_text(ret, b"");
        }
        SerialisationState::from_ptr(this).column_name(ret, Table::from_ref(&table), col_key); // Throws
    }
    ret
}

/// `std::string SerialisationState::describe_column(ConstTableRef, ColKey)`
///
/// # Safety
/// As for [`get_variable_name`], but `table` can be null.
#[export_name = "_ZN5realm4util10serializer18SerialisationState15describe_columnB5cxx11ENS_13ConstTableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn describe_column(
    ret: *mut u8,
    this: *mut u8,
    table: TableRef,
    col_key: i64,
) -> *mut u8 {
    // SAFETY: same contract.
    let describe = |desc: &mut StdString| unsafe {
        if table.table.is_null() || col_key == COLKEY_NULL {
            return;
        }
        let state = SerialisationState::from_ptr(this);
        if let Some(prefix) = state.subquery_prefix_list.as_slice().last() {
            // desc += subquery_prefix_list.back() + value_separator;
            // GCC 13 `__str_concat`: reserve(lhs + rhs), append both.
            with_string(b"", |text| {
                text.reserve(prefix.as_bytes().len() + 1);
                text.append(prefix.as_bytes());
                text.append(b".");
                desc.append(text.as_bytes());
            });
        }
        state.append_column_name(desc, Table::from_ref(&table), col_key); // Throws
    };
    // SAFETY: same contract.
    unsafe { return_built(ret, describe) } // Throws
}

/// `std::string SerialisationState::get_backlink_column_name(ConstTableRef, ColKey)`
///
/// # Safety
/// As for [`get_variable_name`].
#[export_name = "_ZN5realm4util10serializer18SerialisationState24get_backlink_column_nameB5cxx11ENS_13ConstTableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_backlink_column_name(
    ret: *mut u8,
    this: *mut u8,
    from: TableRef,
    col_key: i64,
) -> *mut u8 {
    // SAFETY: same contract. The opposite table is one of the same group.
    unsafe {
        let from = Table::from_ref(&from); // Throws
        get_column_name(ret, this, get_opposite_table(from, col_key), get_opposite_column(from, col_key)) // Throws
    }
}

/// The start of a C++ `LinkMap`.
#[repr(C)]
struct LinkMapHead {
    /// Each is an `ExtendedColumnKey`, which is not used here.
    link_column_keys: StdVec<u8>,
    link_types: StdVec<i32>,
    tables: StdVec<TableRef>,
}
const _: () = assert!(offset_of!(LinkMapHead, link_column_keys) == L::LinkMap_m_link_column_keys);
const _: () = assert!(offset_of!(LinkMapHead, link_types) == L::LinkMap_m_link_types);
const _: () = assert!(offset_of!(LinkMapHead, tables) == L::LinkMap_m_tables);

/// `std::string SerialisationState::describe_columns(const LinkMap&, ColKey)`
///
/// # Safety
/// `this` must be a live `SerialisationState`, and `link_map` a live `LinkMap` with a table. Else
/// as for [`return_text`].
#[export_name = "_ZN5realm4util10serializer18SerialisationState16describe_columnsB5cxx11ERKNS_7LinkMapENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn describe_columns(
    ret: *mut u8,
    this: *mut u8,
    link_map: *const u8,
    target_col_key: i64,
) -> *mut u8 {
    // SAFETY: same contract.
    let describe = |desc: &mut StdString| unsafe {
        let state = SerialisationState::from_ptr(this);
        let links = &*link_map.cast::<LinkMapHead>();
        let separate = |desc: &mut StdString| {
            if !desc.as_bytes().is_empty() {
                desc.append(b".");
            }
        };
        if let Some(prefix) = state.subquery_prefix_list.as_slice().last() {
            desc.append(prefix.as_bytes());
        }
        if !links.link_column_keys.is_empty() {
            separate(desc);
            let build = |text| {
                link_map_description(text, link_map, this); // Throws
            };
            with_result(build, |text| desc.append(text.as_bytes())); // Throws
        }
        let target = links.tables.as_slice().last().expect("a link map has a base table");
        if !target.table.is_null() && target_col_key != COLKEY_NULL {
            separate(desc);
            state.append_column_name(desc, Table::from_ref(target), target_col_key); // Throws
        }
    };
    // SAFETY: same contract.
    unsafe { return_built(ret, describe) } // Throws
}

/// `std::string SerialisationState::describe_expression_type(std::optional<ExpressionComparisonType>)`.
/// The low byte of `opt` is the value, and the next one is set if there is a value.
///
/// # Safety
/// As for [`return_text`].
#[export_name = "_ZN5realm4util10serializer18SerialisationState24describe_expression_typeB5cxx11ESt8optionalINS_24ExpressionComparisonTypeEE"]
pub unsafe extern "C" fn describe_expression_type(ret: *mut u8, _this: *mut u8, opt: u32) -> *mut u8 {
    const _: () = assert!(L::OptionalExpressionComparisonType_SIZE == 2);
    let [value, engaged, ..] = opt.to_le_bytes();
    let text: &[u8] = match value {
        _ if engaged == 0 => b"",
        L::ExpressionComparisonType_Any => b"ANY ",
        L::ExpressionComparisonType_All => b"ALL ",
        L::ExpressionComparisonType_None => b"NONE ",
        _ => b"",
    };
    // SAFETY: same contract.
    unsafe { return_text(ret, text) }
}
