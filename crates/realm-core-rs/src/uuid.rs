//! Port of `realm/uuid.cpp`: `UUID` parsing, validation and formatting, plus
//! the exception type `InvalidUUIDString`. That type is a header-only
//! `std::logic_error` subclass whose vtable, RTTI and destructors only uuid.o
//! emits, so they are defined here.
//!
//! `UUID` is `{ std::array<uint8_t, 16> m_bytes; }`. `std::string` results go
//! through sret and are built like libstdc++ builds them (see unicode.rs), so
//! the heap sees the same allocations.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::throw::{Class, format, throw_foreign};
use crate::abi::layout as L;
use crate::object_id::hex_digits;
use crate::types::{Printable, StringData};
use crate::unicode::{std_string_from_bytes};


#[repr(C)]
#[derive(Clone, Copy)]
pub struct UuidV {
    pub bytes: [u8; 16],
}
const _: () = assert!(core::mem::size_of::<UuidV>() == L::UUID_SIZE);

extern "C-unwind" {
}
extern "C" {
}

/// `throw InvalidUUIDString{util::format("Invalid string format encountered
/// when constructing a UUID: '%1'.", init)}`, in GCC's order: allocate,
/// Printable, format, construct, dispose the temporary, throw.
#[cold]
fn throw_invalid_uuid_string(init: &[u8]) -> ! {
    let fmt = c"Invalid string format encountered when constructing a UUID: '%1'.";
    throw_foreign(Class::StdLogicError, &format(fmt, &[Printable::bytes(init)]))
}

// --- UUID ---

const SIZE_OF_UUID_STRING: usize = 36;

fn is_hyphen_pos(i: usize) -> bool {
    matches!(i, 8 | 13 | 18 | 23)
}

fn is_valid(s: &[u8]) -> bool {
    s.len() == SIZE_OF_UUID_STRING
        && s.iter().enumerate().all(|(i, c)| if is_hyphen_pos(i) { *c == b'-' } else { c.is_ascii_hexdigit() })
}

/// The value of a hex digit.
fn parse_xdigit(ch: u8) -> u8 {
    match ch {
        b'0'..=b'9' => ch - b'0',
        b'a'..=b'f' => ch - b'a' + 10,
        b'A'..=b'F' => ch - b'A' + 10,
        _ => 0xff, // char(-1)
    }
}

impl UuidV {
    fn parse(s: &[u8]) -> Option<UuidV> {
        if !is_valid(s) {
            return None;
        }
        let mut digits = s.iter().filter(|c| **c != b'-').map(|c| parse_xdigit(*c));
        let mut bytes = [0; 16];
        for byte in &mut bytes {
            *byte = digits.next()? << 4 | digits.next()?;
        }
        Some(UuidV { bytes })
    }

    pub(crate) fn format(&self) -> [u8; SIZE_OF_UUID_STRING] {
        let mut out = *b"00000000-0000-0000-0000-000000000000";
        let positions = out.iter_mut().enumerate().filter(|(i, _)| !is_hyphen_pos(*i));
        for ((_, c), digit) in positions.zip(self.bytes.iter().flat_map(|b| hex_digits(*b))) {
            *c = digit;
        }
        out
    }
}

/// `UUID::UUID(StringData init)`: throws if the string is not valid.
///
/// # Safety
/// `init` must be null or readable, and `this` writable.
pub unsafe extern "C-unwind" fn ctor_c1(this: *mut UuidV, init: StringData) {
    // SAFETY: same contract.
    unsafe {
        let init = init.as_bytes().unwrap_or_default();
        this.write(UuidV::parse(init).unwrap_or_else(|| throw_invalid_uuid_string(init)));
    }
}

/// `std::string UUID::to_string() const` (heap capacity 36).
///
/// # Safety
/// `out` must be writable for a `std::string`.
pub unsafe extern "C" fn to_string(out: *mut u8, this: &UuidV) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { std_string_from_bytes(out, &this.format()) };
    out
}
