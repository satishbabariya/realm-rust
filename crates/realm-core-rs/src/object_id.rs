//! Port of `realm/object_id.cpp`: `ObjectId` parsing, formatting, generation
//! and hashing.
//!
//! `ObjectId` is `{ std::array<uint8_t, 12> m_bytes; }`: 12 bytes, trivially
//! copyable, so the x86-64 SysV ABI returns it in RAX:RDX (two INTEGER
//! eightbytes). `ObjectId` below has that layout, as does
//! `std::array<uint8_t, 12>` (`to_bytes`). `Timestamp` (16 bytes) is passed and
//! returned in two registers too.
//!
//! `g_gen_state` (random machine id, process id and sequence start, from
//! `std::random_device`) is built lazily on first use rather than by a static
//! initializer. It is random either way, and only `gen()` reads it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]


/// `ObjectId`
#[derive(Clone, Copy)]
pub struct ObjectId(pub [u8; 12]);

impl ObjectId {
    /// The digits of `to_string()`.
    pub(crate) fn format(&self) -> [u8; 24] {
        let mut digits = [0; 24];
        for (digits, &byte) in digits.as_chunks_mut::<2>().0.iter_mut().zip(&self.0) {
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

impl ObjectId {
    /// `ObjectId::ObjectId(StringData init) noexcept`. Each byte comes from `strtol`
    /// on a NUL-terminated pair of characters. Calling libc's strtol directly keeps
    /// its behaviour on input the (compiled-out) assert would have rejected.
    pub(crate) fn from_hex(hex: &[u8; 24]) -> ObjectId {
        let mut bytes = [0; 12];
        for (byte, digits) in bytes.iter_mut().zip(hex.chunks_exact(2)) {
            let digits = [digits[0], digits[1], 0];
            // SAFETY: `digits` ends with a NUL.
            *byte = unsafe { strtol(digits.as_ptr(), core::ptr::null_mut(), 16) } as u8;
        }
        ObjectId(bytes)
    }

}

/// `ObjectId::ObjectIdBytes ObjectId::to_bytes() const`
pub fn to_bytes(this: &ObjectId) -> ObjectId {
    *this
}
