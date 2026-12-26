//! `util::ExceptionWithBacktrace<E>` (`realm/util/backtrace.hpp`): a standard
//! exception that also holds the backtrace of its throw.
//!
//! `util::bad_alloc`, `util::runtime_error` and `util::invalid_argument` are
//! instances. All that the class has is COMDAT, and the first objects in
//! librealm.a to define it (thread.o, sha_crypto.o and time.o) are ported.
//! It is defined here, because a reference to it from Rust would link those
//! objects. The strong definitions win over the weak ones in other objects.
//! The same holds for the vtable and typeinfo of the class's second base,
//! `detail::ExceptionWithBacktraceBase` (output_stream.o).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::CStr;
use core::mem::offset_of;

use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::backtrace::{materialize_message, ExceptionBase};
use crate::cxx::{operator_delete, PendingException};

extern "C" {
    fn __cxa_pure_virtual();
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];

    #[link_name = "_ZTISt9bad_alloc"]
    static TYPEINFO_STD_BAD_ALLOC: u8;
    #[link_name = "_ZNSt9bad_allocD2Ev"]
    fn std_bad_alloc_d2(this: *mut u8);
    #[link_name = "_ZNKSt9bad_alloc4whatEv"]
    fn std_bad_alloc_what(this: *const u8) -> *const u8;

    #[link_name = "_ZTISt13runtime_error"]
    static TYPEINFO_STD_RUNTIME_ERROR: u8;
    #[link_name = "_ZNSt13runtime_errorD2Ev"]
    fn std_runtime_error_d2(this: *mut u8);
    #[link_name = "_ZNKSt13runtime_error4whatEv"]
    fn std_runtime_error_what(this: *const u8) -> *const u8;

    #[link_name = "_ZTISt16invalid_argument"]
    static TYPEINFO_STD_INVALID_ARGUMENT: u8;
    #[link_name = "_ZNSt16invalid_argumentD2Ev"]
    fn std_invalid_argument_d2(this: *mut u8);
    #[link_name = "_ZNKSt11logic_error4whatEv"]
    fn std_logic_error_what(this: *const u8) -> *const u8;
}

extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn std_runtime_error_c1(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn std_runtime_error_c1_string(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt16invalid_argumentC2EPKc"]
    fn std_invalid_argument_c2(this: *mut u8, what: *const u8);
}

// --- detail::ExceptionWithBacktraceBase ---------------------------------------

#[export_name = "_ZTSN5realm4util6detail26ExceptionWithBacktraceBaseE"]
pub static TS_EXCEPTION_BASE: [u8; 49] = *b"N5realm4util6detail26ExceptionWithBacktraceBaseE\0";

#[export_name = "_ZTIN5realm4util6detail26ExceptionWithBacktraceBaseE"]
pub static TI_EXCEPTION_BASE: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_EXCEPTION_BASE.as_ptr()),
];

/// offset-to-top, typeinfo, `message` (pure).
#[export_name = "_ZTVN5realm4util6detail26ExceptionWithBacktraceBaseE"]
pub static EXCEPTION_BASE_VTABLE: [Slot; 3] = [
    Slot(core::ptr::null()),
    Slot(TI_EXCEPTION_BASE.as_ptr().cast()),
    Slot(__cxa_pure_virtual as *const u8),
];

// --- ExceptionWithBacktrace<E> --------------------------------------------------

/// An `ExceptionWithBacktrace<E>`, where `E` takes `WORDS` words.
#[repr(C)]
struct WithBacktrace<const WORDS: usize> {
    std: [usize; WORDS],
    base: ExceptionBase,
}

type UtilBadAlloc = WithBacktrace<1>;
type UtilRuntimeError = WithBacktrace<2>;
type UtilInvalidArgument = WithBacktrace<2>;

const _: () = assert!(size_of::<UtilBadAlloc>() == L::UtilBadAlloc_SIZE);
const _: () = assert!(offset_of!(UtilBadAlloc, base) == L::UtilBadAlloc_base);
const _: () = assert!(size_of::<UtilRuntimeError>() == L::UtilRuntimeError_SIZE);
const _: () = assert!(offset_of!(UtilRuntimeError, base) == L::UtilRuntimeError_base);
const _: () = assert!(size_of::<UtilInvalidArgument>() == L::UtilInvalidArg_SIZE);
const _: () = assert!(offset_of!(UtilInvalidArgument, base) == L::UtilInvalidArg_base);
const _: () = assert!(L::StdRuntimeError_SIZE == 16 && L::StdLogicError_SIZE == 16);

/// Primary group: offset-to-top, typeinfo, D1, D0, `what`, `message`.
/// Secondary group (`ExceptionWithBacktraceBase`): minus its offset,
/// typeinfo, `message` thunk.
type Vtable = [Slot; 9];
const _: () = assert!(L::UtilBadAlloc_vptr0 == 16 && L::UtilBadAlloc_vptr1 == 64);
const _: () = assert!(L::UtilRuntimeError_vptr0 == 16 && L::UtilRuntimeError_vptr1 == 64);
const _: () = assert!(L::UtilInvalidArg_vptr0 == 16 && L::UtilInvalidArg_vptr1 == 64);

type StdDtor = unsafe extern "C" fn(*mut u8);

impl<const WORDS: usize> WithBacktrace<WORDS> {
    const BASE_OFFSET: usize = offset_of!(Self, base);

    /// What the constructors do after the `E` base is built.
    ///
    /// # Safety
    /// `this` must be writable, with its `E` constructed. (`std::bad_alloc` has only a
    /// vptr, which this sets.)
    unsafe fn finish(this: *mut u8, vtable: &'static Vtable) {
        let this = this.cast::<Self>();
        // SAFETY: same contract.
        unsafe {
            ExceptionBase::construct(&raw mut (*this).base, address_point(&vtable[6..]).cast());
            (&raw mut (*this).std).cast::<*const u8>().write(address_point(vtable));
        }
    }

    /// `~std::string` (the materialized message), `~Backtrace`, `~E`.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    unsafe fn destroy(this: *mut u8, std_dtor: StdDtor) {
        // SAFETY: same contract. `std_dtor` is the destructor of `E`.
        unsafe {
            ExceptionBase::destroy(&raw mut (*this.cast::<Self>()).base);
            std_dtor(this);
        }
    }

    /// `materialize_message()` of the base.
    ///
    /// # Safety
    /// `this` must be constructed.
    unsafe fn what(this: *const u8) -> *const u8 {
        // SAFETY: same contract.
        unsafe { materialize_message(&raw const (*this.cast::<Self>()).base) }
    }
}

/// Defines the typeinfo, vtable and virtual functions of one instance.
macro_rules! instance {
    (
        $T:ident, std: $std_typeinfo:ident, $std_dtor:ident, $std_what:ident;
        #[$ts_name:meta] $TS:ident = $ts:literal;
        #[$ti_name:meta] $TI:ident;
        #[$vt_name:meta] $VT:ident;
        #[$d2_name:meta] $d2:ident;
        #[$d1_name:meta] $d1:ident;
        #[$d0_name:meta] $d0:ident;
        #[$what_name:meta] $what:ident;
        #[$message_name:meta] $message:ident;
        #[$thunk_name:meta] $thunk:ident;
    ) => {
        #[$ts_name]
        pub static $TS: [u8; $ts.len()] = *$ts;

        /// `__vmi_class_type_info`: flags 0, two public non-virtual bases, `E` at 0
        /// and `ExceptionWithBacktraceBase` (`offset_flags` is offset << 8 | public).
        #[$ti_name]
        pub static $TI: [Slot; 7] = [
            Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
            Slot($TS.as_ptr()),
            Slot(0x2_0000_0000usize as *const u8),
            Slot(&raw const $std_typeinfo),
            Slot(0x2usize as *const u8),
            Slot(TI_EXCEPTION_BASE.as_ptr().cast()),
            Slot((($T::BASE_OFFSET << 8) | 0x2) as *const u8),
        ];

        #[$vt_name]
        pub static $VT: Vtable = [
            Slot(core::ptr::null()),
            Slot($TI.as_ptr().cast()),
            Slot($d1 as *const u8),
            Slot($d0 as *const u8),
            Slot($what as *const u8),
            Slot($message as *const u8),
            Slot($T::BASE_OFFSET.wrapping_neg() as *const u8),
            Slot($TI.as_ptr().cast()),
            Slot($thunk as *const u8),
        ];

        /// The base object destructor.
        ///
        /// # Safety
        /// `this` must be constructed, and is not used again.
        #[$d2_name]
        pub unsafe extern "C" fn $d2(this: *mut u8) {
            // SAFETY: same contract.
            unsafe { $T::destroy(this, $std_dtor) }
        }

        /// The complete object destructor. There are no virtual bases, so it is the
        /// same.
        ///
        /// # Safety
        /// `this` must be constructed, and is not used again.
        #[$d1_name]
        pub unsafe extern "C" fn $d1(this: *mut u8) {
            // SAFETY: same contract.
            unsafe { $T::destroy(this, $std_dtor) }
        }

        /// The deleting destructor.
        ///
        /// # Safety
        /// `this` must be constructed and from `operator new`, and is not used again.
        #[$d0_name]
        pub unsafe extern "C" fn $d0(this: *mut u8) {
            // SAFETY: same contract.
            unsafe {
                $T::destroy(this, $std_dtor);
                operator_delete(this, size_of::<$T>());
            }
        }

        /// `what() const noexcept final`.
        ///
        /// # Safety
        /// `this` must be constructed.
        #[$what_name]
        pub unsafe extern "C" fn $what(this: *const u8) -> *const u8 {
            // SAFETY: same contract.
            unsafe { $T::what(this) }
        }

        /// `message() const noexcept`: `E::what()`.
        ///
        /// # Safety
        /// `this` must be constructed.
        #[$message_name]
        pub unsafe extern "C" fn $message(this: *const u8) -> *const u8 {
            // SAFETY: same contract.
            unsafe { $std_what(this) }
        }

        /// `message()` called through the `ExceptionWithBacktraceBase`.
        ///
        /// # Safety
        /// `base` must be that base of a constructed object.
        #[$thunk_name]
        pub unsafe extern "C" fn $thunk(base: *const u8) -> *const u8 {
            // SAFETY: same contract, so the object starts `BASE_OFFSET` before.
            unsafe { $std_what(base.sub($T::BASE_OFFSET)) }
        }
    };
}

instance! {
    UtilBadAlloc, std: TYPEINFO_STD_BAD_ALLOC, std_bad_alloc_d2, std_bad_alloc_what;
    #[export_name = "_ZTSN5realm4util22ExceptionWithBacktraceISt9bad_allocEE"]
    TS_UTIL_BAD_ALLOC = b"N5realm4util22ExceptionWithBacktraceISt9bad_allocEE\0";
    #[export_name = "_ZTIN5realm4util22ExceptionWithBacktraceISt9bad_allocEE"]
    TI_UTIL_BAD_ALLOC;
    #[export_name = "_ZTVN5realm4util22ExceptionWithBacktraceISt9bad_allocEE"]
    UTIL_BAD_ALLOC_VTABLE;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt9bad_allocED2Ev"]
    util_bad_alloc_d2;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt9bad_allocED1Ev"]
    util_bad_alloc_d1;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt9bad_allocED0Ev"]
    util_bad_alloc_d0;
    #[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt9bad_allocE4whatEv"]
    util_bad_alloc_what;
    #[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt9bad_allocE7messageEv"]
    util_bad_alloc_message;
    #[export_name = "_ZThn8_NK5realm4util22ExceptionWithBacktraceISt9bad_allocE7messageEv"]
    util_bad_alloc_message_thunk;
}

instance! {
    UtilRuntimeError, std: TYPEINFO_STD_RUNTIME_ERROR, std_runtime_error_d2, std_runtime_error_what;
    #[export_name = "_ZTSN5realm4util22ExceptionWithBacktraceISt13runtime_errorEE"]
    TS_UTIL_RUNTIME_ERROR = b"N5realm4util22ExceptionWithBacktraceISt13runtime_errorEE\0";
    #[export_name = "_ZTIN5realm4util22ExceptionWithBacktraceISt13runtime_errorEE"]
    TI_UTIL_RUNTIME_ERROR;
    #[export_name = "_ZTVN5realm4util22ExceptionWithBacktraceISt13runtime_errorEE"]
    UTIL_RUNTIME_ERROR_VTABLE;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt13runtime_errorED2Ev"]
    util_runtime_error_d2;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt13runtime_errorED1Ev"]
    util_runtime_error_d1;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt13runtime_errorED0Ev"]
    util_runtime_error_d0;
    #[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt13runtime_errorE4whatEv"]
    util_runtime_error_what;
    #[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt13runtime_errorE7messageEv"]
    util_runtime_error_message;
    #[export_name = "_ZThn16_NK5realm4util22ExceptionWithBacktraceISt13runtime_errorE7messageEv"]
    util_runtime_error_message_thunk;
}

instance! {
    UtilInvalidArgument, std: TYPEINFO_STD_INVALID_ARGUMENT, std_invalid_argument_d2, std_logic_error_what;
    #[export_name = "_ZTSN5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE"]
    TS_UTIL_INVALID_ARG = b"N5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE\0";
    #[export_name = "_ZTIN5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE"]
    TI_UTIL_INVALID_ARG;
    #[export_name = "_ZTVN5realm4util22ExceptionWithBacktraceISt16invalid_argumentEE"]
    UTIL_INVALID_ARG_VTABLE;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED2Ev"]
    util_invalid_arg_d2;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED1Ev"]
    util_invalid_arg_d1;
    #[export_name = "_ZN5realm4util22ExceptionWithBacktraceISt16invalid_argumentED0Ev"]
    util_invalid_arg_d0;
    #[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE4whatEv"]
    util_invalid_arg_what;
    #[export_name = "_ZNK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE7messageEv"]
    util_invalid_arg_message;
    #[export_name = "_ZThn16_NK5realm4util22ExceptionWithBacktraceISt16invalid_argumentE7messageEv"]
    util_invalid_arg_message_thunk;
}

// --- throws -----------------------------------------------------------------------

/// `throw util::bad_alloc();`
#[cold]
pub(crate) fn throw_util_bad_alloc() -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let e = PendingException::new(size_of::<UtilBadAlloc>());
        UtilBadAlloc::finish(e.ptr(), &UTIL_BAD_ALLOC_VTABLE);
        e.throw(TI_UTIL_BAD_ALLOC.as_ptr().cast(), util_bad_alloc_d1)
    }
}

/// `throw util::runtime_error(what);`
#[cold]
pub(crate) fn throw_util_runtime_error(what: &'static CStr) -> ! {
    // SAFETY: as in `throw_util_bad_alloc`.
    unsafe {
        let e = PendingException::new(size_of::<UtilRuntimeError>());
        std_runtime_error_c1(e.ptr(), what.as_ptr().cast()); // Throws
        UtilRuntimeError::finish(e.ptr(), &UTIL_RUNTIME_ERROR_VTABLE);
        e.throw(TI_UTIL_RUNTIME_ERROR.as_ptr().cast(), util_runtime_error_d1)
    }
}

/// `util::runtime_error(const std::string& what)`, which copies `what`.
///
/// # Safety
/// `e` must be writable for a `util::runtime_error`, and `what` a constructed
/// `std::string`.
pub(crate) unsafe fn util_runtime_error_ctor_string(e: *mut u8, what: *const u8) {
    // SAFETY: same contract.
    unsafe {
        std_runtime_error_c1_string(e, what); // Throws
        UtilRuntimeError::finish(e, &UTIL_RUNTIME_ERROR_VTABLE);
    }
}

/// Throws the `util::runtime_error` in `e`.
///
/// # Safety
/// It must be constructed.
pub(crate) unsafe fn throw_constructed_util_runtime_error(e: PendingException) -> ! {
    // SAFETY: same contract. The typeinfo and destructor are those of its class.
    unsafe { e.throw(TI_UTIL_RUNTIME_ERROR.as_ptr().cast(), util_runtime_error_d1) }
}

/// `throw util::invalid_argument(what);`
#[cold]
pub(crate) fn throw_util_invalid_argument(what: &'static CStr) -> ! {
    // SAFETY: as in `throw_util_bad_alloc`.
    unsafe {
        let e = PendingException::new(size_of::<UtilInvalidArgument>());
        std_invalid_argument_c2(e.ptr(), what.as_ptr().cast()); // Throws
        UtilInvalidArgument::finish(e.ptr(), &UTIL_INVALID_ARG_VTABLE);
        e.throw(TI_UTIL_INVALID_ARG.as_ptr().cast(), util_invalid_arg_d1)
    }
}
