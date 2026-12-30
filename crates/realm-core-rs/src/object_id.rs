//! Port of `realm/object_id.cpp`: `ObjectId` parsing, formatting, generation
//! and hashing.
//!
//! `ObjectId` is `{ std::array<uint8_t, 12> m_bytes; }`: 12 bytes, trivially
//! copyable, so the x86-64 SysV ABI returns it in RAX:RDX (two INTEGER
//! eightbytes). `ObjectIdV` below has that layout, as does
//! `std::array<uint8_t, 12>` (`to_bytes`). `Timestamp` (16 bytes) is passed and
//! returned in two registers too.
//!
//! `g_gen_state` (random machine id, process id and sequence start, from
//! `std::random_device`) is built lazily on first use rather than by a static
//! initializer. It is random either way, and only `gen()` reads it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::types::StringData;
use crate::unicode::std_string_from_bytes;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjectIdV {
    pub bytes: [u8; 12],
}
const _: () = assert!(core::mem::size_of::<ObjectIdV>() == L::ObjectId_SIZE);

impl ObjectIdV {
    /// The digits of `to_string()`.
    pub(crate) fn format(&self) -> [u8; 24] {
        let mut digits = [0; 24];
        for (digits, &byte) in digits.chunks_exact_mut(2).zip(&self.bytes) {
            digits.copy_from_slice(&hex_digits(byte));
        }
        digits
    }
}

extern "C" {
    fn strtol(s: *const u8, end: *mut *mut u8, base: i32) -> i64;
}

/// The two lower case hex digits of `byte`.
pub(crate) fn hex_digits(byte: u8) -> [u8; 2] {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    [byte >> 4, byte & 0xf].map(|digit| DIGITS[usize::from(digit)])
}

impl ObjectIdV {
    /// `ObjectId::ObjectId(StringData init) noexcept`. Each byte comes from `strtol`
    /// on a NUL-terminated pair of characters. Calling libc's strtol directly keeps
    /// its behaviour on input the (compiled-out) assert would have rejected.
    fn from_hex(hex: &[u8; 24]) -> ObjectIdV {
        let mut bytes = [0; 12];
        for (byte, digits) in bytes.iter_mut().zip(hex.chunks_exact(2)) {
            let digits = [digits[0], digits[1], 0];
            // SAFETY: `digits` ends with a NUL.
            *byte = unsafe { strtol(digits.as_ptr(), core::ptr::null_mut(), 16) } as u8;
        }
        ObjectIdV { bytes }
    }

}

/// # Safety
/// `init` must have 24 readable bytes, and `this` must be writable.
#[export_name = "_ZN5realm8ObjectIdC1ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_from_string_c1(this: *mut ObjectIdV, init: StringData) {
    // SAFETY: same contract.
    unsafe { this.write(ObjectIdV::from_hex(&*init.data.cast())) }
}

/// `std::string ObjectId::to_string() const` (sret). The C++ returns
/// `{buffer, 24}`, which heap-allocates exactly 25 bytes.
///
/// # Safety
/// `out` must be writable for a `std::string`.
#[export_name = "_ZNK5realm8ObjectId9to_stringB5cxx11Ev"]
pub unsafe extern "C" fn to_string(out: *mut u8, this: &ObjectIdV) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { std_string_from_bytes(out, &this.format()) };
    out
}

/// `ObjectId::ObjectIdBytes ObjectId::to_bytes() const`
pub extern "C" fn to_bytes(this: &ObjectIdV) -> ObjectIdV {
    *this
}
