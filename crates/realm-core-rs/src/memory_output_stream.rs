//! `util::MemoryOutputStream` (`realm/util/memory_stream.hpp`): an `std::ostream`
//! that writes to a buffer of the caller.
//!
//! Its members are inline in C++. The vtables, VTT and construction vtable are weak
//! and first emitted by group.o, so `group/memory_streams.rs` defines them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomPinned;
use core::mem::{offset_of, replace};
use core::ptr::null_mut;

use crate::abi::layout as L;
use crate::cxx::OnUnwind;

extern "C" {
    #[link_name = "_ZTCN5realm4util18MemoryOutputStreamE0_So"]
    static CV_OSTREAM_IN_MOS: [u8; 0];
    #[link_name = "_ZTVN5realm4util18MemoryOutputStreamE"]
    static VT_MOS: [u8; 0];
    #[link_name = "_ZTVN5realm4util21MemoryOutputStreambufE"]
    static VT_MOSB: [u8; 0];
    #[link_name = "_ZTVSt15basic_streambufIcSt11char_traitsIcEE"]
    static VT_BASIC_STREAMBUF: [u8; 0];
    #[link_name = "_ZTCN5realm4util17MemoryInputStreamE0_Si"]
    static CV_ISTREAM_IN_MIS: [u8; 0];
    #[link_name = "_ZTVSo"]
    static VT_OSTREAM: [u8; 0];
    #[link_name = "_ZTVSt9basic_iosIcSt11char_traitsIcEE"]
    static VT_BASIC_IOS: [u8; 0];
    #[link_name = "_ZNSt6localeD1Ev"]
    fn locale_d1(l: *mut u8);
    #[link_name = "_ZNSt6locale7classicEv"]
    fn locale_classic() -> *const u8;
    #[link_name = "_ZNSt8ios_baseD2Ev"]
    fn ios_base_d2(this: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZNSt8ios_baseC2Ev"]
    fn ios_base_c2(this: *mut u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE4initEPSt15basic_streambufIcS1_E"]
    fn basic_ios_init(this: *mut u8, sb: *mut u8);
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5imbueERKSt6locale"]
    fn basic_ios_imbue(ret: *mut u8, this: *mut u8, loc: *const u8) -> *mut u8;
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE4fillEc"]
    fn basic_ios_set_fill(this: *mut u8, c: i32) -> i8;
    #[link_name = "_ZNSt9basic_iosIcSt11char_traitsIcEE5clearESt12_Ios_Iostate"]
    fn ios_clear(ios: *mut u8, state: i32);
    #[link_name = "_ZNSt6localeC1Ev"]
    fn locale_c1(l: *mut u8);
}

/// `std::locale`: a pointer to a shared implementation.
#[repr(transparent)]
pub(crate) struct Locale(pub(crate) *mut u8);

/// libstdc++'s `std::basic_ios<char>`. An `std::ostream` has one as its virtual base.
#[repr(C)]
pub(crate) struct Ios {
    vptr: *const u8,
    precision: i64,
    width: i64,
    flags: i32,
    exception: i32,
    state: i32,
    /// The rest of `std::ios_base` up to its locale, which only libstdc++ uses.
    base: [u32; 43],
    pub(crate) locale: Locale,
    tie: *mut u8,
    fill: u8,
    fill_init: bool,
    streambuf: *mut Streambuf,
    ctype: *const u8,
    num_put: *const u8,
    num_get: *const u8,
}
const _: () = assert!(size_of::<Ios>() == L::StdBasicIos_SIZE);
const _: () = assert!(offset_of!(Ios, precision) == L::IosBase_M_precision);
const _: () = assert!(offset_of!(Ios, width) == L::IosBase_M_width);
const _: () = assert!(offset_of!(Ios, flags) == L::IosBase_M_flags);
const _: () = assert!(offset_of!(Ios, exception) == L::IosBase_M_exception);
const _: () = assert!(offset_of!(Ios, state) == L::IosBase_M_streambuf_state);
const _: () = assert!(offset_of!(Ios, locale) + size_of::<Locale>() == L::StdIosBase_SIZE);
const _: () = assert!(offset_of!(Ios, tie) == L::StdIosBase_SIZE);
const _: () = assert!(offset_of!(Ios, fill) == L::BasicIos_M_fill);
const _: () = assert!(offset_of!(Ios, fill_init) == L::BasicIos_M_fill_init);
const _: () = assert!(offset_of!(Ios, ctype) == L::BasicIos_M_ctype);

impl Ios {
    /// `basic_ios()`, before `init`. The caller sets the vptr.
    ///
    /// # Safety
    /// `this` must be writable, and the object must stay in place.
    unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            ios_base_c2(this.cast());
            (&raw mut (*this).tie).write(null_mut());
            (&raw mut (*this).fill).write(0);
            (&raw mut (*this).fill_init).write(false);
            (&raw mut (*this).streambuf).write(null_mut());
            (&raw mut (*this).ctype).write(null_mut());
            (&raw mut (*this).num_put).write(null_mut());
            (&raw mut (*this).num_get).write(null_mut());
        }
    }

    /// `std::ios_base::floatfield` and `std::ios_base::scientific`.
    pub(crate) const FLOATFIELD: u32 = 0x104;
    pub(crate) const SCIENTIFIC: u32 = 0x100;
    /// `std::ios_base::basefield`, `std::ios_base::dec` and `std::ios_base::hex`.
    pub(crate) const BASEFIELD: u32 = L::IosFmt_basefield;
    pub(crate) const DEC: u32 = 2;
    pub(crate) const HEX: u32 = L::IosFmt_hex;

    pub(crate) fn width(&self) -> i64 {
        self.width
    }
    pub(crate) fn set_width(&mut self, width: i64) {
        self.width = width;
    }
    /// `precision(precision)`: returns the old one.
    pub(crate) fn set_precision(&mut self, precision: i64) -> i64 {
        replace(&mut self.precision, precision)
    }
    /// Replaces the format flags in `mask`.
    pub(crate) fn set_flags(&mut self, mask: u32, value: u32) {
        self.flags = (self.flags as u32 & !mask | value) as i32;
    }
    /// `fill(c)`.
    pub(crate) fn set_fill(&mut self, c: u8) {
        // SAFETY: the stream is constructed.
        unsafe { basic_ios_set_fill((&raw mut *self).cast(), i32::from(c)) }; // Throws
    }
    /// `exceptions(mask)`: throws if the stream already has such a state.
    pub(crate) fn set_exceptions(&mut self, mask: i32) {
        self.exception = mask;
        self.set_state(0);
    }
    /// `setstate(state)`.
    pub(crate) fn set_state(&mut self, state: i32) {
        // SAFETY: the stream is constructed.
        unsafe { ios_clear((&raw mut *self).cast(), self.state | state) }; // Throws
    }
    /// `imbue(std::locale::classic())`.
    pub(crate) fn imbue_classic(&mut self) {
        let mut old = Locale(null_mut());
        // SAFETY: the stream is constructed. `old` gets the locale that it had, which is
        // then destroyed.
        unsafe {
            basic_ios_imbue((&raw mut old).cast(), (&raw mut *self).cast(), locale_classic()); // Throws
            locale_d1((&raw mut old).cast());
        }
    }
    /// `!stream`: whether an operation failed.
    pub(crate) fn fail(&self) -> bool {
        self.state & L::IosBase_failbit_badbit != 0
    }
    pub(crate) fn streambuf(&self) -> *mut Streambuf {
        self.streambuf
    }
}

/// The `std::basic_ios` of any stream. It is a virtual base, so the vtable has its offset.
///
/// # Safety
/// `stream` must be a constructed `std::ostream` or `std::istream`. Nothing may use its
/// `ios` while the result is in use.
pub(crate) unsafe fn ios_of<'a>(stream: *mut u8) -> &'a mut Ios {
    // SAFETY: same contract. The offset is the third word before the address point.
    unsafe {
        let vptr = *stream.cast::<*const isize>();
        &mut *stream.offset(*vptr.sub(3)).cast()
    }
}

/// `std::basic_streambuf<char>`, whose subclass `MemoryOutputStreambuf` adds nothing.
/// The chars from `pbase` to `pptr` are written, and there is room up to `epptr`.
#[repr(C)]
pub(crate) struct Streambuf {
    pub(crate) vptr: *const u8,
    get_area: [*mut u8; 3],
    pub(crate) pbase: *mut u8,
    pub(crate) pptr: *mut u8,
    pub(crate) epptr: *mut u8,
    locale: Locale,
}
const _: () = assert!(size_of::<Streambuf>() == L::MemoryOutputStreambuf_SIZE);

impl Streambuf {
    /// `basic_streambuf()`: no buffer, and the global locale.
    ///
    /// # Safety
    /// `this` must be writable.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (&raw mut (*this).vptr).write(vtable(&raw const VT_BASIC_STREAMBUF, 16));
            (&raw mut (*this).get_area).write([null_mut(); 3]);
            (&raw mut (*this).pbase).write(null_mut());
            (&raw mut (*this).pptr).write(null_mut());
            (&raw mut (*this).epptr).write(null_mut());
            locale_c1((&raw mut (*this).locale).cast());
        }
    }

    /// `~basic_streambuf()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (&raw mut (*this).vptr).write(vtable(&raw const VT_BASIC_STREAMBUF, 16));
            locale_d1((&raw mut (*this).locale).cast());
        }
    }
}

/// A `std::ostream` that is no part of a derived class. It must stay in place.
#[repr(C)]
pub(crate) struct Ostream {
    vptr: *const u8,
    ios: Ios,
    _pinned: PhantomPinned,
}
const _: () = assert!(size_of::<Ostream>() == L::StdOstream_SIZE);

impl Ostream {
    /// `std::ostream(streambuf)`
    ///
    /// # Safety
    /// `this` must be writable, and the stream must stay in place. The buffer must be constructed,
    /// and exist as long as the stream uses it.
    pub(crate) unsafe fn construct(this: *mut Self, streambuf: *mut Streambuf) {
        // SAFETY: same contract. The virtual base is first.
        unsafe {
            let ios = &raw mut (*this).ios;
            Ios::construct(ios);
            let on_unwind = OnUnwind::new(this, Self::destroy);
            (&raw mut (*this).vptr).write(vtable(&raw const VT_OSTREAM, 24));
            (&raw mut (*ios).vptr).write(vtable(&raw const VT_OSTREAM, 64));
            basic_ios_init(ios.cast(), streambuf.cast()); // Throws
            on_unwind.disarm();
        }
    }

    /// `~basic_ostream()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (&raw mut (*this).vptr).write(vtable(&raw const VT_OSTREAM, 24));
            (&raw mut (*this).ios.vptr).write(vtable(&raw const VT_BASIC_IOS, 16));
            ios_base_d2((&raw mut (*this).ios).cast());
        }
    }

    pub(crate) fn ios(&mut self) -> &mut Ios {
        &mut self.ios
    }

    pub(crate) fn as_ptr(&mut self) -> *mut u8 {
        (&raw mut *self).cast()
    }
}

/// A C++ `util::MemoryOutputStream`.
///
/// `ios` points to `streambuf`, so libstdc++ changes that while Rust has a `&mut` to the
/// stream. `PhantomPinned` tells the compiler that such a reference is not unique.
#[repr(C)]
pub(crate) struct MemoryOutputStream {
    vptr: *const u8,
    streambuf: Streambuf,
    ios: Ios,
    _pinned: PhantomPinned,
}
const _: () = assert!(size_of::<MemoryOutputStream>() == L::MemoryOutputStream_SIZE);

/// The address `offset` bytes into a vtable.
fn vtable(table: *const [u8; 0], offset: usize) -> *const u8 {
    table.cast::<u8>().wrapping_add(offset)
}

impl MemoryOutputStream {
    /// `MemoryOutputStream()`.
    ///
    /// # Safety
    /// `this` must be writable. The stream must stay in place.
    pub(crate) unsafe fn construct(this: *mut Self) {
        // SAFETY: same contract. The parts are constructed in the order of C++: the
        // virtual base first, whose `init` only stores the address of the streambuf.
        unsafe {
            let ios = &raw mut (*this).ios;
            let streambuf = &raw mut (*this).streambuf;
            Ios::construct(ios);
            (&raw mut (*this).vptr).write(vtable(&raw const CV_OSTREAM_IN_MOS, 24));
            (&raw mut (*ios).vptr).write(vtable(&raw const CV_OSTREAM_IN_MOS, 64));
            basic_ios_init(ios.cast(), streambuf.cast()); // Throws
            (&raw mut (*this).vptr).write(vtable(&raw const VT_MOS, 24));
            (&raw mut (*ios).vptr).write(vtable(&raw const VT_MOS, 64));

            Streambuf::construct(streambuf);
            (&raw mut (*streambuf).vptr).write(vtable(&raw const VT_MOSB, 16));
        }
    }

    /// `~MemoryOutputStream()`.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. `~ios_base` gets the vptrs that it has in C++, because
        // it calls the callbacks registered on the stream.
        unsafe {
            Streambuf::destroy(&raw mut (*this).streambuf);
            (&raw mut (*this).vptr).write(vtable(&raw const CV_OSTREAM_IN_MOS, 24));
            (&raw mut (*this).ios.vptr).write(vtable(&raw const VT_BASIC_IOS, 16));
            ios_base_d2((&raw mut (*this).ios).cast());
        }
    }

    /// `imbue(std::locale::classic()); fill(fill);`
    pub(crate) fn imbue_classic(&mut self, fill: u8) {
        self.ios.imbue_classic(); // Throws
        self.ios.set_fill(fill); // Throws
    }

    /// `set_buffer(begin, end)`: writes start at `begin`, and errors are cleared.
    ///
    /// # Safety
    /// The buffer must be writable while the stream writes to it.
    pub(crate) unsafe fn set_buffer(&mut self, begin: *mut u8, len: usize) {
        self.streambuf.pbase = begin;
        self.streambuf.pptr = begin;
        // SAFETY: same contract. The stream is constructed.
        unsafe {
            self.streambuf.epptr = begin.add(len);
            ios_clear((&raw mut self.ios).cast(), 0); // Throws
        }
    }

    /// `size()`: the number of chars written to the buffer.
    pub(crate) fn size(&self) -> usize {
        self.streambuf.pptr.addr() - self.streambuf.pbase.addr()
    }

    pub(crate) fn ios(&mut self) -> &mut Ios {
        &mut self.ios
    }

    /// The `std::ostream` that this starts with.
    pub(crate) fn as_ostream(&mut self) -> *mut u8 {
        (&raw mut *self).cast()
    }
}

/// A C++ `util::MemoryInputStream`: a `std::istream`, its `MemoryInputStreambuf`, and the virtual base.
#[repr(C)]
pub(crate) struct MemoryInputStream {
    vptr: *const u8,
    /// `_M_gcount`
    count: i64,
    streambuf: Streambuf,
    /// The other members of the `MemoryInputStreambuf`, which memory_stream.rs uses.
    span: [*const u8; 3],
    ios: Ios,
    _pinned: PhantomPinned,
}
const _: () = {
    assert!(offset_of!(MemoryInputStream, streambuf) == 0x10 && offset_of!(MemoryInputStream, ios) == 0x68);
    assert!(size_of::<MemoryInputStream>() == 0x170);
};

impl MemoryInputStream {
    /// `~MemoryInputStream()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. The vptrs are as in `MemoryOutputStream::destroy`.
        unsafe {
            Streambuf::destroy(&raw mut (*this).streambuf);
            (&raw mut (*this).count).write(0);
            (&raw mut (*this).vptr).write(vtable(&raw const CV_ISTREAM_IN_MIS, 24));
            (&raw mut (*this).ios.vptr).write(vtable(&raw const VT_BASIC_IOS, 16));
            ios_base_d2((&raw mut (*this).ios).cast());
        }
    }
}
