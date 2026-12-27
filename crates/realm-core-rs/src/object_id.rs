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
use crate::array_timestamp::Timestamp;
use crate::string_data::murmur2_or_cityhash;
use crate::types::StringData;
use crate::unicode::std_string_from_bytes;
use core::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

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
    fn time(t: *mut i64) -> i64;
    fn getrandom(buf: *mut u8, len: usize, flags: u32) -> isize;
}

struct GeneratorState {
    machine_id: i32,
    process_id: i32,
    seq: AtomicU32,
}

/// `std::random_device{}()`: 4 random bytes.
fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        let free = &mut b[got..];
        // SAFETY: `free` is writable.
        let r = unsafe { getrandom(free.as_mut_ptr(), free.len(), 0) };
        got += usize::try_from(r).unwrap_or(0); // tries again after an error
    }
    u32::from_ne_bytes(b)
}

fn gen_state() -> &'static GeneratorState {
    static STATE: OnceLock<GeneratorState> = OnceLock::new();
    // Constructor initializer order: machine_id, process_id, seq.
    STATE.get_or_init(|| {
        let machine_id = random_u32() as i32;
        let process_id = random_u32() as i32;
        let seq = AtomicU32::new(random_u32());
        GeneratorState { machine_id, process_id, seq }
    })
}

/// The two lower case hex digits of `byte`.
pub(crate) fn hex_digits(byte: u8) -> [u8; 2] {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    [byte >> 4, byte & 0xf].map(|digit| DIGITS[usize::from(digit)])
}

/// `static bool ObjectId::is_valid_str(StringData str) noexcept`. `std::isxdigit`
/// in the "C" locale, which the trace runner never changes, is ASCII hex.
///
/// # Safety
/// `s` must be null or readable.
#[export_name = "_ZN5realm8ObjectId12is_valid_strENS_10StringDataE"]
pub unsafe extern "C" fn is_valid_str(s: StringData) -> bool {
    // SAFETY: same contract.
    let s = unsafe { s.as_bytes() }.unwrap_or_default();
    s.len() == 24 && s.iter().all(u8::is_ascii_hexdigit)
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

    /// `ObjectId::ObjectId(Timestamp d, int machine_id, int process_id) noexcept`
    fn from_timestamp(d: Timestamp, machine_id: i32, process_id: i32) -> ObjectIdV {
        let seq = gen_state().seq.fetch_add(1, Ordering::Relaxed);
        let mut b = [0; 12];
        // Big endian so that memcmp can be used for comparison.
        b[0..4].copy_from_slice(&(d.seconds as u32).to_be_bytes());
        b[4..7].copy_from_slice(&machine_id.to_ne_bytes()[..3]);
        b[7..9].copy_from_slice(&process_id.to_ne_bytes()[..2]);
        b[9..12].copy_from_slice(&seq.to_be_bytes()[1..]);
        ObjectIdV { bytes: b }
    }
}

/// # Safety
/// `init` must have 24 readable bytes, and `this` must be writable.
#[export_name = "_ZN5realm8ObjectIdC1ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_from_string_c1(this: *mut ObjectIdV, init: StringData) {
    // SAFETY: same contract.
    unsafe { this.write(ObjectIdV::from_hex(&*init.data.cast())) }
}

/// # Safety
/// As for [`ctor_from_string_c1`].
#[export_name = "_ZN5realm8ObjectIdC2ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_from_string_c2(this: *mut ObjectIdV, init: StringData) {
    // SAFETY: same contract.
    unsafe { ctor_from_string_c1(this, init) }
}

/// `ObjectId::ObjectId(const ObjectIdBytes& init) noexcept`
///
/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm8ObjectIdC1ERKSt5arrayIhLm12EE"]
pub unsafe extern "C" fn ctor_from_bytes_c1(this: *mut ObjectIdV, init: &[u8; 12]) {
    // SAFETY: same contract.
    unsafe { this.write(ObjectIdV { bytes: *init }) }
}

/// # Safety
/// As for [`ctor_from_bytes_c1`].
#[export_name = "_ZN5realm8ObjectIdC2ERKSt5arrayIhLm12EE"]
pub unsafe extern "C" fn ctor_from_bytes_c2(this: *mut ObjectIdV, init: &[u8; 12]) {
    // SAFETY: same contract.
    unsafe { ctor_from_bytes_c1(this, init) }
}

/// # Safety
/// `this` must be writable.
#[export_name = "_ZN5realm8ObjectIdC1ENS_9TimestampEii"]
pub unsafe extern "C" fn ctor_from_timestamp_c1(this: *mut ObjectIdV, d: Timestamp, machine_id: i32, process_id: i32) {
    // SAFETY: same contract.
    unsafe { this.write(ObjectIdV::from_timestamp(d, machine_id, process_id)) }
}

/// # Safety
/// As for [`ctor_from_timestamp_c1`].
#[export_name = "_ZN5realm8ObjectIdC2ENS_9TimestampEii"]
pub unsafe extern "C" fn ctor_from_timestamp_c2(this: *mut ObjectIdV, d: Timestamp, machine_id: i32, process_id: i32) {
    // SAFETY: same contract.
    unsafe { ctor_from_timestamp_c1(this, d, machine_id, process_id) }
}

/// `static ObjectId ObjectId::gen()`
#[export_name = "_ZN5realm8ObjectId3genEv"]
pub extern "C" fn gen() -> ObjectIdV {
    let st = gen_state();
    // SAFETY: `time` takes null.
    let seconds = unsafe { time(core::ptr::null_mut()) };
    let now = Timestamp { seconds, nanoseconds: 0, is_null: false };
    ObjectIdV::from_timestamp(now, st.machine_id, st.process_id)
}

/// `Timestamp ObjectId::get_timestamp() const`
#[export_name = "_ZNK5realm8ObjectId13get_timestampEv"]
pub extern "C" fn get_timestamp(this: &ObjectIdV) -> Timestamp {
    let [a, b, c, d, ..] = this.bytes;
    // Timestamp(int64_t seconds, int32_t nanoseconds): the seconds widen unsigned.
    Timestamp { seconds: i64::from(u32::from_be_bytes([a, b, c, d])), nanoseconds: 0, is_null: false }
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
#[export_name = "_ZNK5realm8ObjectId8to_bytesEv"]
pub extern "C" fn to_bytes(this: &ObjectIdV) -> ObjectIdV {
    *this
}

/// `size_t ObjectId::hash() const noexcept`
#[export_name = "_ZNK5realm8ObjectId4hashEv"]
pub extern "C" fn hash(this: &ObjectIdV) -> usize {
    // SAFETY: the bytes are readable.
    unsafe { murmur2_or_cityhash(this.bytes.as_ptr(), 12) }
}
