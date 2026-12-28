//! The class objects and destructors of `util::MemoryOutputStream` and `util::MemoryInputStream`.
//!
//! They are inline in C++. group.o is the first member of its archive that has a copy, so the link
//! takes them from there, and this module has to define them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::operator_delete;
use crate::memory_output_stream::{MemoryInputStream, MemoryOutputStream, Streambuf};

core::arch::global_asm!(include_str!("memory_streams.s"), options(att_syntax));

/// The complete object that a pointer to its virtual base `std::basic_ios` is part of.
///
/// # Safety
/// `base` must be such a base, of an object that is not destroyed yet.
unsafe fn complete_object<T>(base: *mut u8) -> *mut T {
    // SAFETY: same contract. The offset to the object is the third word before the address point.
    unsafe {
        let vptr = *base.cast::<*const isize>();
        base.offset(*vptr.sub(3)).cast()
    }
}

/// `~MemoryOutputStreambuf()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util21MemoryOutputStreambufD1Ev"]
pub unsafe extern "C" fn memory_output_streambuf_d1(this: *mut Streambuf) {
    // SAFETY: same contract. The class adds no members to its base.
    unsafe { Streambuf::destroy(this) }
}

/// # Safety
/// As for [`memory_output_streambuf_d1`].
#[export_name = "_ZN5realm4util21MemoryOutputStreambufD2Ev"]
pub unsafe extern "C" fn memory_output_streambuf_d2(this: *mut Streambuf) {
    // SAFETY: same contract.
    unsafe { Streambuf::destroy(this) }
}

/// # Safety
/// As for [`memory_output_streambuf_d1`], and `this` must be from `new`.
#[export_name = "_ZN5realm4util21MemoryOutputStreambufD0Ev"]
pub unsafe extern "C" fn memory_output_streambuf_d0(this: *mut Streambuf) {
    // SAFETY: same contract.
    unsafe {
        Streambuf::destroy(this);
        operator_delete(this.cast(), L::MemoryOutputStreambuf_SIZE);
    }
}

/// `~MemoryInputStreambuf()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util20MemoryInputStreambufD1Ev"]
pub unsafe extern "C" fn memory_input_streambuf_d1(this: *mut Streambuf) {
    // SAFETY: same contract. The members after the base need no destructor.
    unsafe { Streambuf::destroy(this) }
}

/// # Safety
/// As for [`memory_input_streambuf_d1`].
#[export_name = "_ZN5realm4util20MemoryInputStreambufD2Ev"]
pub unsafe extern "C" fn memory_input_streambuf_d2(this: *mut Streambuf) {
    // SAFETY: same contract.
    unsafe { Streambuf::destroy(this) }
}

/// # Safety
/// As for [`memory_input_streambuf_d1`], and `this` must be from `new`.
#[export_name = "_ZN5realm4util20MemoryInputStreambufD0Ev"]
pub unsafe extern "C" fn memory_input_streambuf_d0(this: *mut Streambuf) {
    // SAFETY: same contract.
    unsafe {
        Streambuf::destroy(this);
        operator_delete(this.cast(), L::MemoryInputStreambuf_SIZE);
    }
}

/// `~MemoryOutputStream()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util18MemoryOutputStreamD1Ev"]
pub unsafe extern "C" fn memory_output_stream_d1(this: *mut MemoryOutputStream) {
    // SAFETY: same contract.
    unsafe { MemoryOutputStream::destroy(this) }
}

/// # Safety
/// As for [`memory_output_stream_d1`], and `this` must be from `new`.
#[export_name = "_ZN5realm4util18MemoryOutputStreamD0Ev"]
pub unsafe extern "C" fn memory_output_stream_d0(this: *mut MemoryOutputStream) {
    // SAFETY: same contract.
    unsafe {
        MemoryOutputStream::destroy(this);
        operator_delete(this.cast(), size_of::<MemoryOutputStream>());
    }
}

/// The destructor through the virtual base.
///
/// # Safety
/// `base` must be the `std::basic_ios` of a stream for which [`memory_output_stream_d1`] can be called.
#[export_name = "_ZTv0_n24_N5realm4util18MemoryOutputStreamD1Ev"]
pub unsafe extern "C" fn memory_output_stream_d1_thunk(base: *mut u8) {
    // SAFETY: same contract.
    unsafe { memory_output_stream_d1(complete_object(base)) }
}

/// # Safety
/// As for [`memory_output_stream_d1_thunk`], and the stream must be from `new`.
#[export_name = "_ZTv0_n24_N5realm4util18MemoryOutputStreamD0Ev"]
pub unsafe extern "C" fn memory_output_stream_d0_thunk(base: *mut u8) {
    // SAFETY: same contract.
    unsafe { memory_output_stream_d0(complete_object(base)) }
}

/// `~MemoryInputStream()`
///
/// # Safety
/// `this` must be constructed, and is not used again.
#[export_name = "_ZN5realm4util17MemoryInputStreamD1Ev"]
pub unsafe extern "C" fn memory_input_stream_d1(this: *mut MemoryInputStream) {
    // SAFETY: same contract.
    unsafe { MemoryInputStream::destroy(this) }
}

/// # Safety
/// As for [`memory_input_stream_d1`], and `this` must be from `new`.
#[export_name = "_ZN5realm4util17MemoryInputStreamD0Ev"]
pub unsafe extern "C" fn memory_input_stream_d0(this: *mut MemoryInputStream) {
    // SAFETY: same contract.
    unsafe {
        MemoryInputStream::destroy(this);
        operator_delete(this.cast(), size_of::<MemoryInputStream>());
    }
}

/// The destructor through the virtual base.
///
/// # Safety
/// `base` must be the `std::basic_ios` of a stream for which [`memory_input_stream_d1`] can be called.
#[export_name = "_ZTv0_n24_N5realm4util17MemoryInputStreamD1Ev"]
pub unsafe extern "C" fn memory_input_stream_d1_thunk(base: *mut u8) {
    // SAFETY: same contract.
    unsafe { memory_input_stream_d1(complete_object(base)) }
}

/// # Safety
/// As for [`memory_input_stream_d1_thunk`], and the stream must be from `new`.
#[export_name = "_ZTv0_n24_N5realm4util17MemoryInputStreamD0Ev"]
pub unsafe extern "C" fn memory_input_stream_d0_thunk(base: *mut u8) {
    // SAFETY: same contract.
    unsafe { memory_input_stream_d0(complete_object(base)) }
}
