//! Port of `realm/uuid.cpp`: `UUID` parsing, validation and formatting, plus
//! the exception type `InvalidUUIDString`. That type is a header-only
//! `std::logic_error` subclass whose vtable, RTTI and destructors only uuid.o
//! emits, so they are defined here.
//!
//! `UUID` is `{ std::array<uint8_t, 16> m_bytes; }`. `std::string` results go
//! through sret and are built like libstdc++ builds them (see unicode.rs), so
//! the heap sees the same allocations.

use crate::abi::layout as L;
use crate::unicode::{std_string_from_bytes, std_string_init_resized, StringDataV};

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

#[repr(C)]
pub struct UuidV {
    pub bytes: [u8; 16],
}
const _: () = assert!(core::mem::size_of::<UuidV>() == L::UUID_SIZE);

extern "C-unwind" {
    #[link_name = "_ZN5realm4util6formatB5cxx11EPKcSt16initializer_listINS0_9PrintableEE"]
    fn util_format(out: *mut u8, fmt: *const u8, list: *const u8, len: usize);
    #[link_name = "_ZNSt11logic_errorC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn logic_error_ctor_c2(this: *mut u8, what: *const u8);
    #[link_name = "__cxa_throw"]
    fn cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}
extern "C" {
    #[link_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
    fn printable_from_string_data(this: *mut u8, s: StringDataV);
    #[link_name = "_ZNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEE10_M_disposeEv"]
    fn std_string_dispose(this: *mut u8);
    #[link_name = "__cxa_allocate_exception"]
    fn cxa_allocate_exception(size: usize) -> *mut u8;
    #[link_name = "_ZNSt11logic_errorD2Ev"]
    fn logic_error_dtor_d2(this: *mut u8);
    #[link_name = "_ZNKSt11logic_error4whatEv"]
    fn logic_error_what(this: *const u8) -> *const u8;
    #[link_name = "_ZTISt11logic_error"]
    static TYPEINFO_LOGIC_ERROR: u8;
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    /// `size_t util::base64_encode(Span<const char> in, Span<char> out) noexcept`
    #[link_name = "_ZN5realm4util13base64_encodeENS0_4SpanIKcLm18446744073709551615EEENS1_IcLm18446744073709551615EEE"]
    fn base64_encode(in_ptr: *const u8, in_len: usize, out_ptr: *mut u8, out_len: usize) -> usize;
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

#[inline(always)]
unsafe fn set_vptr(this: *mut u8) {
    *(this as *mut *const u8) = (INVALID_UUID_STRING_VTABLE.as_ptr() as *const u8).wrapping_add(16);
}

/// `InvalidUUIDString::~InvalidUUIDString()` D2: reset the vptr, then destroy the base.
#[export_name = "_ZN5realm17InvalidUUIDStringD2Ev"]
pub unsafe extern "C" fn invalid_uuid_string_d2(this: *mut u8) {
    set_vptr(this);
    logic_error_dtor_d2(this);
}

/// D1 (no virtual bases, so the same as D2).
#[export_name = "_ZN5realm17InvalidUUIDStringD1Ev"]
pub unsafe extern "C" fn invalid_uuid_string_d1(this: *mut u8) {
    invalid_uuid_string_d2(this);
}

/// D0: D1, then `operator delete(this, sizeof(InvalidUUIDString))`.
#[export_name = "_ZN5realm17InvalidUUIDStringD0Ev"]
pub unsafe extern "C" fn invalid_uuid_string_d0(this: *mut u8) {
    invalid_uuid_string_d2(this);
    operator_delete(this, INVALID_UUID_STRING_SIZE);
}

/// `throw InvalidUUIDString{util::format("Invalid string format encountered
/// when constructing a UUID: '%1'.", init)}`, in GCC's order: allocate,
/// Printable, format, construct, dispose the temporary, throw. With
/// `panic=abort`, the unwind aborts at the first Rust frame.
#[cold]
unsafe fn throw_invalid_uuid_string(init: StringDataV) -> ! {
    let e = cxa_allocate_exception(INVALID_UUID_STRING_SIZE);
    let mut printable = [0u64; 4];
    printable_from_string_data(printable.as_mut_ptr().cast(), init);
    let mut s = [0u64; L::StdString_SIZE / 8];
    let sp = s.as_mut_ptr().cast::<u8>();
    util_format(
        sp,
        c"Invalid string format encountered when constructing a UUID: '%1'.".as_ptr().cast(),
        printable.as_ptr().cast(),
        1,
    );
    logic_error_ctor_c2(e, sp);
    set_vptr(e);
    std_string_dispose(sp);
    cxa_throw(e, TI_INVALID_UUID_STRING.as_ptr().cast(), invalid_uuid_string_d1)
}

// --- UUID ---

static HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const SIZE_OF_UUID_STRING: usize = 36;
const NULL_UUID_STRING: &[u8; 36] = b"00000000-0000-0000-0000-000000000000";
const HYPHEN_POS_0: usize = 8;
const HYPHEN_POS_1: usize = 13;
const HYPHEN_POS_2: usize = 18;
const HYPHEN_POS_3: usize = 23;
const HYPHEN: u8 = b'-';

#[inline(always)]
fn is_hyphen_pos(i: usize) -> bool {
    i == HYPHEN_POS_0 || i == HYPHEN_POS_1 || i == HYPHEN_POS_2 || i == HYPHEN_POS_3
}

#[inline(always)]
fn is_hex_digit(c: u8) -> bool {
    c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || (b'A'..=b'F').contains(&c)
}

#[inline(always)]
fn parse_xdigit(ch: u8) -> u8 {
    match ch {
        b'0'..=b'9' => ch - b'0',
        b'a'..=b'f' => ch - b'a' + 10,
        b'A'..=b'F' => ch - b'A' + 10,
        _ => 0xff, // char(-1)
    }
}

/// `static bool UUID::is_valid_string(StringData str) noexcept`
#[export_name = "_ZN5realm4UUID15is_valid_stringENS_10StringDataE"]
pub unsafe extern "C" fn is_valid_string(s: StringDataV) -> bool {
    if s.size != SIZE_OF_UUID_STRING {
        return false;
    }
    let at = |i: usize| *s.data.add(i);
    if at(HYPHEN_POS_0) != HYPHEN || at(HYPHEN_POS_1) != HYPHEN || at(HYPHEN_POS_2) != HYPHEN || at(HYPHEN_POS_3) != HYPHEN {
        return false;
    }
    let mut i = 0usize;
    while i < SIZE_OF_UUID_STRING {
        if is_hyphen_pos(i) {
            i += 1;
        }
        if !is_hex_digit(at(i)) {
            return false;
        }
        i += 1;
    }
    true
}

/// `UUID::UUID(StringData init)`: `m_bytes{}` first, then validate (throws), then parse.
unsafe fn ctor(this: *mut UuidV, init: StringDataV) {
    (*this).bytes = [0; 16];
    if !is_valid_string(init) {
        throw_invalid_uuid_string(init);
    }
    let mut j = 0usize;
    for i in 0..16 {
        if is_hyphen_pos(j) {
            j += 1;
        }
        // `parse_xdigit(..) << 4` is an int shift truncated to uint8_t; `+=` wraps.
        (*this).bytes[i] = parse_xdigit(*init.data.add(j)) << 4;
        j += 1;
        (*this).bytes[i] = (*this).bytes[i].wrapping_add(parse_xdigit(*init.data.add(j)));
        j += 1;
    }
}

#[export_name = "_ZN5realm4UUIDC1ENS_10StringDataE"]
pub unsafe extern "C-unwind" fn ctor_c1(this: *mut UuidV, init: StringDataV) {
    ctor(this, init)
}

#[export_name = "_ZN5realm4UUIDC2ENS_10StringDataE"]
pub unsafe extern "C-unwind" fn ctor_c2(this: *mut UuidV, init: StringDataV) {
    ctor(this, init)
}

/// `std::string UUID::to_string() const`: `std::string ret(null_uuid_string)`
/// (heap capacity 36), then the hex digits are written over it, skipping hyphens.
#[export_name = "_ZNK5realm4UUID9to_stringB5cxx11Ev"]
pub unsafe extern "C" fn to_string(out: *mut u8, this: *const UuidV) -> *mut u8 {
    std_string_from_bytes(out, NULL_UUID_STRING);
    let p = *(out.add(L::StdString_ptr) as *const *mut u8);
    let mut mod_ndx = 0usize;
    for &b in (*this).bytes.iter() {
        *p.add(mod_ndx) = HEX_DIGITS[(b >> 4) as usize];
        mod_ndx += 1;
        *p.add(mod_ndx) = HEX_DIGITS[(b & 0xf) as usize];
        mod_ndx += 1;
        if is_hyphen_pos(mod_ndx) {
            mod_ndx += 1;
        }
    }
    out
}

/// `std::string UUID::to_base64() const`: `encode_buffer.resize(24)` (heap
/// capacity 30), then `util::base64_encode`.
#[export_name = "_ZNK5realm4UUID9to_base64B5cxx11Ev"]
pub unsafe extern "C" fn to_base64(out: *mut u8, this: *const UuidV) -> *mut u8 {
    let bytes: [u8; 16] = (*this).bytes;
    let n = 4 * ((16 + 2) / 3); // util::base64_encoded_size(UUID::num_bytes)
    let p = std_string_init_resized(out, n);
    base64_encode(bytes.as_ptr(), 16, p, n);
    out
}
