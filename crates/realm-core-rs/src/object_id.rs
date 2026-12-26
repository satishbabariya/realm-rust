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
    let mut got = 0usize;
    while got < 4 {
        let r = unsafe { getrandom(b.as_mut_ptr().add(got), 4 - got, 0) };
        if r > 0 {
            got += r as usize;
        }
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

static HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// `static bool ObjectId::is_valid_str(StringData str) noexcept`. `std::isxdigit`
/// in the "C" locale, which the trace runner never changes, is ASCII hex.
#[export_name = "_ZN5realm8ObjectId12is_valid_strENS_10StringDataE"]
pub unsafe extern "C" fn is_valid_str(s: StringData) -> bool {
    s.size == 24 && (0..s.size).all(|i| (*s.data.add(i)).is_ascii_hexdigit())
}

/// `ObjectId::ObjectId(StringData init) noexcept`. Each byte comes from `strtol`
/// on a NUL-terminated pair of characters. Calling libc's strtol directly keeps
/// its behaviour on input the (compiled-out) assert would have rejected.
unsafe fn ctor_from_string(this: *mut ObjectIdV, init: StringData) {
    let mut buf = [0u8; 3];
    let mut j = 0usize;
    for i in 0..12 {
        buf[0] = *init.data.add(j);
        j += 1;
        buf[1] = *init.data.add(j);
        j += 1;
        (*this).bytes[i] = strtol(buf.as_ptr(), core::ptr::null_mut(), 16) as u8;
    }
}

#[export_name = "_ZN5realm8ObjectIdC1ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_from_string_c1(this: *mut ObjectIdV, init: StringData) {
    ctor_from_string(this, init)
}

#[export_name = "_ZN5realm8ObjectIdC2ENS_10StringDataE"]
pub unsafe extern "C" fn ctor_from_string_c2(this: *mut ObjectIdV, init: StringData) {
    ctor_from_string(this, init)
}

/// `ObjectId::ObjectId(const ObjectIdBytes& init) noexcept`
#[export_name = "_ZN5realm8ObjectIdC1ERKSt5arrayIhLm12EE"]
pub unsafe extern "C" fn ctor_from_bytes_c1(this: *mut ObjectIdV, init: *const [u8; 12]) {
    (*this).bytes = *init;
}

#[export_name = "_ZN5realm8ObjectIdC2ERKSt5arrayIhLm12EE"]
pub unsafe extern "C" fn ctor_from_bytes_c2(this: *mut ObjectIdV, init: *const [u8; 12]) {
    (*this).bytes = *init;
}

/// `ObjectId::ObjectId(Timestamp d, int machine_id, int process_id) noexcept`
unsafe fn ctor_from_timestamp(this: *mut ObjectIdV, d: Timestamp, machine_id: i32, process_id: i32) {
    let b = &mut (*this).bytes;
    let sec = d.seconds as u32;
    // Big endian so that memcmp can be used for comparison.
    b[0] = (sec >> 24) as u8;
    b[1] = ((sec >> 16) & 0xff) as u8;
    b[2] = ((sec >> 8) & 0xff) as u8;
    b[3] = (sec & 0xff) as u8;
    b[4..7].copy_from_slice(&machine_id.to_ne_bytes()[..3]);
    b[7..9].copy_from_slice(&process_id.to_ne_bytes()[..2]);
    let r = gen_state().seq.fetch_add(1, Ordering::Relaxed);
    b[9] = ((r >> 16) & 0xff) as u8;
    b[10] = ((r >> 8) & 0xff) as u8;
    b[11] = (r & 0xff) as u8;
}

#[export_name = "_ZN5realm8ObjectIdC1ENS_9TimestampEii"]
pub unsafe extern "C" fn ctor_from_timestamp_c1(this: *mut ObjectIdV, d: Timestamp, machine_id: i32, process_id: i32) {
    ctor_from_timestamp(this, d, machine_id, process_id)
}

#[export_name = "_ZN5realm8ObjectIdC2ENS_9TimestampEii"]
pub unsafe extern "C" fn ctor_from_timestamp_c2(this: *mut ObjectIdV, d: Timestamp, machine_id: i32, process_id: i32) {
    ctor_from_timestamp(this, d, machine_id, process_id)
}

/// `static ObjectId ObjectId::gen()`
#[export_name = "_ZN5realm8ObjectId3genEv"]
pub unsafe extern "C" fn gen() -> ObjectIdV {
    let st = gen_state();
    let mut id = ObjectIdV { bytes: [0; 12] };
    let ts = Timestamp { seconds: time(core::ptr::null_mut()), nanoseconds: 0, is_null: false };
    ctor_from_timestamp(&mut id, ts, st.machine_id, st.process_id);
    id
}

/// `Timestamp ObjectId::get_timestamp() const`
#[export_name = "_ZNK5realm8ObjectId13get_timestampEv"]
pub unsafe extern "C" fn get_timestamp(this: *const ObjectIdV) -> Timestamp {
    let b = &(*this).bytes;
    let sec: u32 = ((b[0] as u32) << 24)
        .wrapping_add((b[1] as u32) << 16)
        .wrapping_add((b[2] as u32) << 8)
        .wrapping_add(b[3] as u32);
    // Timestamp(int64_t seconds, int32_t nanoseconds): `sec` widens unsigned.
    Timestamp { seconds: sec as i64, nanoseconds: 0, is_null: false }
}

/// `std::string ObjectId::to_string() const` (sret). The C++ returns
/// `{buffer, 24}`, which heap-allocates exactly 25 bytes.
#[export_name = "_ZNK5realm8ObjectId9to_stringB5cxx11Ev"]
pub unsafe extern "C" fn to_string(out: *mut u8, this: *const ObjectIdV) -> *mut u8 {
    let mut buffer = [0u8; 24];
    for (i, &c) in (*this).bytes.iter().enumerate() {
        buffer[2 * i] = HEX_DIGITS[(c >> 4) as usize];
        buffer[2 * i + 1] = HEX_DIGITS[(c & 0xf) as usize];
    }
    std_string_from_bytes(out, &buffer);
    out
}

/// `ObjectId::ObjectIdBytes ObjectId::to_bytes() const`
#[export_name = "_ZNK5realm8ObjectId8to_bytesEv"]
pub unsafe extern "C" fn to_bytes(this: *const ObjectIdV) -> ObjectIdV {
    *this
}

/// `size_t ObjectId::hash() const noexcept`
#[export_name = "_ZNK5realm8ObjectId4hashEv"]
pub unsafe extern "C" fn hash(this: *const ObjectIdV) -> usize {
    murmur2_or_cityhash((*this).bytes.as_ptr(), 12)
}
