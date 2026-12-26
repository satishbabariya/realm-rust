//! Port of `upstream/src/realm/util/timestamp_formatter.cpp`:
//! `TimestampFormatter(Config)` (C1 = C2), `format(time_t, long)` and
//! `make_format_segments(const Config&)`.
//!
//! `format` mirrors the inlined `util::put_time` (getloc copy, `use_facet`, locale
//! released, `strlen`, `widen(' ')`, `time_put::put`), the `'.' << setw(n) << value`
//! fraction and the `!m_out` check that throws `std::runtime_error`.

#![allow(clashing_extern_declarations)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};
use core::mem::{offset_of, MaybeUninit};
use core::ptr::null_mut;

use crate::abi::layout as L;
use crate::cxx::PendingException;
use crate::libstdcxx::StdString;
use crate::memory_output_stream::{Locale, MemoryOutputStream, Streambuf};
use crate::time::{util_gmtime, util_localtime};
use crate::to_string::insert_char;
use crate::types::StringView;
use crate::utilities::Tm;

const BUFFER_SIZE: usize = 64;

/// `enum class Precision`, as C++ stores it.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct Precision(i32);

impl Precision {
    /// The number of digits and what one unit of the last one is in nanoseconds.
    fn digits(self) -> Option<(i64, i64)> {
        match self.0 {
            1 => Some((3, 1_000_000)),
            2 => Some((6, 1_000)),
            3 => Some((9, 1)),
            _ => None,
        }
    }
}

/// `std::pair<std::string, const char*>`: the format up to and including its first
/// `%S` or `%T`, and the rest. The fraction goes between them.
#[repr(C)]
pub(crate) struct Segments {
    first: StdString,
    second: *const c_char,
}

/// A C++ `TimestampFormatter`.
#[repr(C)]
pub struct TimestampFormatter {
    utc_time: bool,
    precision: Precision,
    segments: Segments,
    /// The part that `out` has written is initialized.
    buffer: MaybeUninit<[u8; BUFFER_SIZE]>,
    out: MemoryOutputStream,
}
const _: () = assert!(size_of::<TimestampFormatter>() == L::TimestampFormatter_SIZE);
const _: () = assert!(offset_of!(TimestampFormatter, precision) == 4);
const _: () = assert!(offset_of!(TimestampFormatter, segments) == 8);
const _: () = assert!(offset_of!(TimestampFormatter, buffer) == 48);
const _: () = assert!(offset_of!(TimestampFormatter, out) == 112);

/// A C++ `TimestampFormatter::Config`. It is passed in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Config {
    utc_time: bool,
    precision: Precision,
    format: *const c_char,
}
const _: () = assert!(size_of::<Config>() == L::TimestampFormatterConfig_SIZE);

extern "C" {
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_d1(l: *mut u8);
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn runtime_error_d1(p: *mut u8);
    #[link_name = "_ZTISt13runtime_error"]
    static TI_RUNTIME_ERROR: u8;
}

extern "C-unwind" {
    #[link_name = "_ZNSt6localeC1ERKS_"]
    fn locale_copy(l: *mut u8, other: *const u8);
    #[link_name = "_ZSt9use_facetISt8time_putIcSt19ostreambuf_iteratorIcSt11char_traitsIcEEEERKT_RKSt6locale"]
    fn use_facet_time_put(l: *const u8) -> *const u8;
    #[link_name = "_ZNKSt9basic_iosIcSt11char_traitsIcEE5widenEc"]
    fn basic_ios_widen(ios: *const u8, c: i32) -> i8;
    #[link_name = "_ZNKSt8time_putIcSt19ostreambuf_iteratorIcSt11char_traitsIcEEE3putES3_RSt8ios_basecPK2tmPKcSB_"]
    fn time_put_put(
        this: *const u8,
        out: OstreambufIterator,
        io: *mut u8,
        fill: i32,
        tm: &Tm,
        beg: *const u8,
        end: *const u8,
    ) -> OstreambufIterator;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn ostream_insert_long(out: *mut u8, v: i64) -> *mut u8;
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn runtime_error_ctor(p: *mut u8, what: *const u8);
}

/// `std::ostreambuf_iterator<char>`, which is passed and returned in two registers.
#[repr(C)]
pub struct OstreambufIterator {
    sbuf: *mut Streambuf,
    failed: u64,
}

/// The length of the first segment of `format`, or `None` if it has no seconds.
fn first_segment(format: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i < format.len() {
        if format[i] == b'%' {
            i += 1;
            if matches!(format.get(i), Some(b'S' | b'T')) {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// # Safety
/// `ret` must be writable, and `format` a C string that outlives it.
unsafe fn construct_segments(ret: *mut Segments, format: *const c_char) {
    // SAFETY: same contract.
    let bytes = unsafe { CStr::from_ptr(format) }.to_bytes();
    let len = first_segment(bytes).unwrap_or(0);
    // SAFETY: same contract.
    unsafe {
        StdString::construct_from(&raw mut (*ret).first, &bytes[..len]); // Throws
        (&raw mut (*ret).second).write(format.add(len));
    }
}

/// `static auto TimestampFormatter::make_format_segments(const Config&)` (sret).
///
/// # Safety
/// `ret` must be writable, and the format a C string that outlives it.
#[export_name = "_ZN5realm4util18TimestampFormatter20make_format_segmentsB5cxx11ERKNS1_6ConfigE"]
pub(crate) unsafe extern "C-unwind" fn make_format_segments(ret: *mut Segments, config: &Config) -> *mut Segments {
    // SAFETY: same contract.
    unsafe { construct_segments(ret, config.format) }; // Throws
    ret
}

impl TimestampFormatter {
    /// The constructor.
    ///
    /// # Safety
    /// `this` must be writable, and the format a C string that outlives it. The
    /// formatter must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self, config: Config) {
        // SAFETY: same contract.
        unsafe {
            (&raw mut (*this).utc_time).write(config.utc_time);
            (&raw mut (*this).precision).write(config.precision);
            construct_segments(&raw mut (*this).segments, config.format); // Throws
            MemoryOutputStream::construct(&raw mut (*this).out); // Throws
            (*this).out.imbue_classic(b'0'); // Throws
        }
    }

    /// The destructor.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            MemoryOutputStream::destroy(&raw mut (*this).out);
            StdString::destroy(&raw mut (*this).segments.first);
        }
    }
}

/// The base object constructor.
///
/// # Safety
/// As for [`TimestampFormatter::construct`].
#[export_name = "_ZN5realm4util18TimestampFormatterC2ENS1_6ConfigE"]
pub unsafe extern "C-unwind" fn timestamp_formatter_c2(this: *mut TimestampFormatter, config: Config) {
    // SAFETY: same contract.
    unsafe { TimestampFormatter::construct(this, config) } // Throws
}

/// The complete object constructor, which is the same.
///
/// # Safety
/// As for [`TimestampFormatter::construct`].
#[export_name = "_ZN5realm4util18TimestampFormatterC1ENS1_6ConfigE"]
pub unsafe extern "C-unwind" fn timestamp_formatter_c1(this: *mut TimestampFormatter, config: Config) {
    // SAFETY: same contract.
    unsafe { TimestampFormatter::construct(this, config) } // Throws
}

/// The inlined `util::put_time(out, tm, format)`.
fn put_time(out: &mut MemoryOutputStream, tm: &Tm, format: &[u8]) {
    let ios = out.ios();
    let mut locale = Locale(null_mut());
    let range = format.as_ptr_range();
    // SAFETY: the stream is constructed. `locale` is a copy that is destroyed once; the
    // stream's own locale keeps the facet. `range` is a readable format.
    unsafe {
        let locale = (&raw mut locale).cast();
        locale_copy(locale, (&raw const ios.locale).cast());
        let facet = use_facet_time_put(locale); // Throws
        locale_d1(locale);
        let sbuf = ios.streambuf();
        let begin = OstreambufIterator { sbuf, failed: u64::from(sbuf.is_null()) };
        let ios = (&raw mut *ios).cast();
        let fill = basic_ios_widen(ios, i32::from(b' ')); // Throws
        time_put_put(facet, begin, ios, i32::from(fill), tm, range.start, range.end); // Throws
    }
}

#[cold]
fn throw_format_failed() -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let e = PendingException::new(L::StdRuntimeError_SIZE);
        runtime_error_ctor(e.ptr(), c"Failed to format timestamp".as_ptr().cast()); // Throws
        e.throw(&raw const TI_RUNTIME_ERROR, runtime_error_d1)
    }
}

/// `std::string_view TimestampFormatter::format(std::time_t, long)`. The result is in
/// the formatter's buffer.
///
/// # Safety
/// `this` must be constructed, and its format must still exist.
#[export_name = "_ZN5realm4util18TimestampFormatter6formatEll"]
pub unsafe extern "C-unwind" fn format(this: &mut TimestampFormatter, time: i64, nanoseconds: i64) -> StringView {
    let mut tm = MaybeUninit::<Tm>::uninit();
    // SAFETY: both write all of `tm` or throw.
    let tm = unsafe {
        if this.utc_time {
            util_gmtime(tm.as_mut_ptr(), time); // Throws
        } else {
            util_localtime(tm.as_mut_ptr(), time); // Throws
        }
        tm.assume_init()
    };
    let buffer = this.buffer.as_mut_ptr().cast::<u8>();
    let out = &mut this.out;
    // SAFETY: the buffer is part of the formatter, as is the stream.
    unsafe { out.set_buffer(buffer, BUFFER_SIZE) }; // Throws
    put_time(out, &tm, this.segments.first.as_bytes()); // Throws
    if let Some((width, unit)) = this.precision.digits() {
        // SAFETY: the stream is constructed.
        unsafe {
            insert_char(out.as_ostream(), b'.'); // Throws
            out.ios().set_width(width);
            ostream_insert_long(out.as_ostream(), nanoseconds / unit); // Throws
        }
    }
    // SAFETY: the second segment is the end of the format, which is a C string.
    put_time(out, &tm, unsafe { CStr::from_ptr(this.segments.second) }.to_bytes()); // Throws
    if out.ios().fail() {
        throw_format_failed();
    }
    StringView { len: out.size(), data: buffer }
}
