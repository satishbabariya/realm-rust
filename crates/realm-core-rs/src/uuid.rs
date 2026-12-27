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

use crate::abi::layout as L;
use crate::abi::vtable::address_point;
use crate::base64;
use crate::cxx::{operator_delete, PendingException, StdStringObj};
use crate::db::{format_into, p_bytes};
use crate::object_id::hex_digits;
use crate::types::StringData;
use crate::unicode::{std_string_dispose, std_string_from_bytes, std_string_init_resized};

pub use crate::abi::vtable::Slot;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct UuidV {
    pub bytes: [u8; 16],
}
const _: () = assert!(core::mem::size_of::<UuidV>() == L::UUID_SIZE);

extern "C-unwind" {
    #[link_name = "_ZNSt11logic_errorC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn logic_error_ctor_c2(this: *mut u8, what: *const u8);
}
extern "C" {
    #[link_name = "_ZNSt11logic_errorD2Ev"]
    fn logic_error_dtor_d2(this: *mut u8);
    #[link_name = "_ZNKSt11logic_error4whatEv"]
    fn logic_error_what(this: *const u8) -> *const u8;
    #[link_name = "_ZTISt11logic_error"]
    static TYPEINFO_LOGIC_ERROR: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
}

// --- InvalidUUIDString : std::logic_error (sizeof == sizeof(std::logic_error)) ---

const INVALID_UUID_STRING_SIZE: usize = L::InvalidUUIDString_SIZE;

#[export_name = "_ZTSN5realm17InvalidUUIDStringE"]
pub static TS_INVALID_UUID_STRING: [u8; 28] = *b"N5realm17InvalidUUIDStringE\0";

#[export_name = "_ZTIN5realm17InvalidUUIDStringE"]
pub static TI_INVALID_UUID_STRING: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_INVALID_UUID_STRING.as_ptr()),
    Slot(&raw const TYPEINFO_LOGIC_ERROR),
];

/// Layout copied from uuid.o: offset-to-top, typeinfo, D1, D0, `logic_error::what`.
#[export_name = "_ZTVN5realm17InvalidUUIDStringE"]
pub static INVALID_UUID_STRING_VTABLE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(TI_INVALID_UUID_STRING.as_ptr().cast()),
    Slot(invalid_uuid_string_d1 as *const u8),
    Slot(invalid_uuid_string_d0 as *const u8),
    Slot(logic_error_what as *const u8),
];

/// `InvalidUUIDString::~InvalidUUIDString()` D2: reset the vptr, then destroy the base.
///
/// # Safety
/// `this` must be an `InvalidUUIDString` that is not used again.
#[export_name = "_ZN5realm17InvalidUUIDStringD2Ev"]
pub unsafe extern "C" fn invalid_uuid_string_d2(this: *mut u8) {
    // SAFETY: the object starts with its vptr.
    unsafe {
        this.cast::<*const u8>().write(address_point(&INVALID_UUID_STRING_VTABLE));
        logic_error_dtor_d2(this);
    }
}

/// D1 (no virtual bases, so the same as D2).
///
/// # Safety
/// As for [`invalid_uuid_string_d2`].
#[export_name = "_ZN5realm17InvalidUUIDStringD1Ev"]
pub unsafe extern "C" fn invalid_uuid_string_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { invalid_uuid_string_d2(this) }
}

/// D0: D1, then `operator delete(this, sizeof(InvalidUUIDString))`.
///
/// # Safety
/// As for [`invalid_uuid_string_d2`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm17InvalidUUIDStringD0Ev"]
pub unsafe extern "C" fn invalid_uuid_string_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        invalid_uuid_string_d2(this);
        operator_delete(this, INVALID_UUID_STRING_SIZE);
    }
}

/// `throw InvalidUUIDString{util::format("Invalid string format encountered
/// when constructing a UUID: '%1'.", init)}`, in GCC's order: allocate,
/// Printable, format, construct, dispose the temporary, throw.
#[cold]
fn throw_invalid_uuid_string(init: &[u8]) -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let pe = PendingException::new(INVALID_UUID_STRING_SIZE);
        let mut s = StdStringObj::new();
        format_into(
            s.ptr(),
            c"Invalid string format encountered when constructing a UUID: '%1'.",
            &[p_bytes(init)],
        );
        s.constructed(std_string_dispose);
        logic_error_ctor_c2(pe.ptr(), s.ptr());
        pe.ptr().cast::<*const u8>().write(address_point(&INVALID_UUID_STRING_VTABLE));
        s.destroy();
        pe.throw(TI_INVALID_UUID_STRING.as_ptr().cast(), invalid_uuid_string_d1)
    }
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

/// `static bool UUID::is_valid_string(StringData str) noexcept`
///
/// # Safety
/// `s` must be null or readable.
#[export_name = "_ZN5realm4UUID15is_valid_stringENS_10StringDataE"]
pub unsafe extern "C" fn is_valid_string(s: StringData) -> bool {
    // SAFETY: same contract.
    is_valid(unsafe { s.as_bytes() }.unwrap_or_default())
}

/// `UUID::UUID(StringData init)`: throws if the string is not valid.
///
/// # Safety
/// `init` must be null or readable, and `this` writable.
#[export_name = "_ZN5realm4UUIDC1ENS_10StringDataE"]
pub unsafe extern "C-unwind" fn ctor_c1(this: *mut UuidV, init: StringData) {
    // SAFETY: same contract.
    unsafe {
        let init = init.as_bytes().unwrap_or_default();
        this.write(UuidV::parse(init).unwrap_or_else(|| throw_invalid_uuid_string(init)));
    }
}

/// # Safety
/// As for [`ctor_c1`].
#[export_name = "_ZN5realm4UUIDC2ENS_10StringDataE"]
pub unsafe extern "C-unwind" fn ctor_c2(this: *mut UuidV, init: StringData) {
    // SAFETY: same contract.
    unsafe { ctor_c1(this, init) } // Throws
}

/// `std::string UUID::to_string() const` (heap capacity 36).
///
/// # Safety
/// `out` must be writable for a `std::string`.
#[export_name = "_ZNK5realm4UUID9to_stringB5cxx11Ev"]
pub unsafe extern "C" fn to_string(out: *mut u8, this: &UuidV) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { std_string_from_bytes(out, &this.format()) };
    out
}

/// `std::string UUID::to_base64() const`: `encode_buffer.resize(24)` (heap
/// capacity 30), then `util::base64_encode`.
///
/// # Safety
/// `out` must be writable for a `std::string`.
#[export_name = "_ZNK5realm4UUID9to_base64B5cxx11Ev"]
pub unsafe extern "C" fn to_base64(out: *mut u8, this: &UuidV) -> *mut u8 {
    let mut encoded = [0; 24];
    base64::encode(&this.bytes, &mut encoded);
    // SAFETY: `std_string_init_resized` returns the string's `encoded.len()` characters.
    unsafe { std_string_init_resized(out, encoded.len()).cast::<[u8; 24]>().write(encoded) };
    out
}
