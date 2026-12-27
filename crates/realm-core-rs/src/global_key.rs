//! Port of `upstream/src/realm/global_key.cpp`: `operator<<` / `operator>>`
//! for `GlobalKey`, `GlobalKey::to_string`, `GlobalKey::from_string` and
//! `GlobalKey::GlobalKey(Mixed)`.
//!
//! `GlobalKey` is `{ uint64_t m_lo; uint64_t m_hi; }`; the default value is
//! `{-1, -1}`.
//!
//! `operator<<` writes `'{' << setw(4) << right << setfill('0') << hex << hi
//! << '-' << ... << lo << '}' << setfill(' ') << setw(0)`.
//!
//! `operator>>` reads up to and including `'}'` into a `std::string` under
//! an `istream::sentry`, then `from_string`; on `InvalidArgument` it stores
//! the default key and sets failbit. The Rust runs the same body under
//! `cxx::try_catch_invalid_argument`, so `from_string` really throws (as
//! its allocations show) and an `InvalidArgument` rethrown by the stream is
//! handled too; any other exception (`bad_alloc`, a stream's
//! `ios_base::failure`) propagates as in the C++.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::{try_catch_invalid_argument, CxxObj, PendingException, StdStringObj};
use crate::exceptions::invalid_argument_c1;
use crate::memory_output_stream::ios_of as ios;
use crate::serializer::string_push_back;
use crate::sha_crypto::sha1;
use crate::to_string::{
    destroy_ostringstream, insert_char, ostream_insert_ulong, ostringstream_ctor, ostringstream_str,
    release_ostringstream_buf, OSTRINGSTREAM_WORDS,
};
use crate::types::StringData;
use crate::unicode::std_string_from_bytes;

extern "C" {
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TYPEINFO_INVALID_ARGUMENT: u8;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_dtor(this: *mut u8);
}

extern "C-unwind" {
    #[link_name = "_ZNSi6sentryC1ERSib"]
    fn istream_sentry_c1(sentry: *mut u8, is: *mut u8, noskipws: bool);
    #[link_name = "_ZNSi3getERc"]
    fn istream_get(is: *mut u8, c: *mut u8) -> *mut u8;
}

/// A C++ `GlobalKey`. It is returned in RAX (lo) and RDX (hi).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GlobalKey {
    lo: u64,
    hi: u64,
}
const _: () = {
    use core::mem::offset_of;
    assert!(size_of::<GlobalKey>() == L::GlobalKey_SIZE);
    assert!(offset_of!(GlobalKey, lo) == L::GlobalKey_m_lo && offset_of!(GlobalKey, hi) == L::GlobalKey_m_hi);
    assert!(size_of::<MixedArg>() == L::Mixed_SIZE);
    assert!(offset_of!(MixedArg, m_type) == L::Mixed_m_type && offset_of!(MixedArg, a) == L::Mixed_string_val);
    assert!(L::ObjectId_SIZE == 12 && L::UUID_SIZE == 16);
};

impl GlobalKey {
    /// `GlobalKey()`.
    const DEFAULT: GlobalKey = GlobalKey { lo: u64::MAX, hi: u64::MAX };

    /// `GlobalKey(uint64_t h, uint64_t l)`
    pub(crate) const fn new(hi: u64, lo: u64) -> GlobalKey {
        GlobalKey { lo, hi }
    }

    pub(crate) const fn lo(self) -> u64 {
        self.lo
    }

    pub(crate) const fn hi(self) -> u64 {
        self.hi
    }

    /// `GlobalKey(Mixed pk)`
    ///
    /// # Safety
    /// A string in `pk` must be readable.
    pub(crate) unsafe fn from_mixed(pk: &crate::types::Mixed) -> GlobalKey {
        let pk = MixedArg { m_type: pk.m_type as i32, _pad: 0, a: pk.w[0], b: pk.w[1] };
        // SAFETY: same contract.
        unsafe { global_key_from_mixed(&pk) } // Throws
    }

    /// `get_local_key(sync_file_id)`: the `ObjKey` that this squeezes into. The file's own id
    /// counts as 0.
    pub(crate) fn local_key(self, sync_file_id: u64) -> i64 {
        let hi = if self.hi == sync_file_id { 0 } else { self.hi };
        let a = self.lo & 0xff;
        let b = (hi & 0xff) << 8;
        let c = (self.lo & 0xffff_ff00) << 8;
        let d = (hi & 0x3fff_ff00) << 32;
        (a | b | c | d) as i64
    }

    /// `GlobalKey(ObjKey squeezed, uint64_t sync_file_id)`: the reverse of [`Self::local_key`].
    pub(crate) fn from_local_key(key: i64, sync_file_id: u64) -> GlobalKey {
        let key = key as u64;
        let lo = (key & 0xff) | ((key & 0xff_ffff_0000) >> 8);
        let hi = ((key & 0xff00) >> 8) | ((key & 0xffff_ff00_0000_0000) >> 32);
        GlobalKey { lo, hi: if hi == 0 { sync_file_id } else { hi } }
    }
}

/// `Mixed`, passed by value in memory (24 bytes, trivially copyable).
#[repr(C)]
pub struct MixedArg {
    m_type: i32,
    _pad: i32,
    a: u64,
    b: u64,
}

// `&std::ctype<char>::do_widen`, for the devirtualisation checks GCC inlines
// into `widen()`. The symbol is weak (an inline virtual) and the first
// librealm.a member emitting it used to be chunked_binary.o; a plain Rust
// reference would extract that member (now ported) from the archive. A
// weak undefined reference never extracts anything and still binds to the
// copy the linked C++ objects emit (or libstdc++'s).
core::arch::global_asm!(
    ".pushsection .data.rel.ro.realm_rs_do_widen_addr,\"aw\",@progbits",
    ".p2align 3",
    ".globl realm_rs_do_widen_addr",
    ".hidden realm_rs_do_widen_addr",
    "realm_rs_do_widen_addr:",
    ".quad _ZNKSt5ctypeIcE8do_widenEc",
    ".weak _ZNKSt5ctypeIcE8do_widenEc",
    ".popsection",
);
extern "C" {
    static realm_rs_do_widen_addr: *const ();
}
/// The address of `std::ctype<char>::do_widen` (see above).
pub(crate) fn do_widen_addr() -> *const () {
    // SAFETY: the word is a constant.
    unsafe { realm_rs_do_widen_addr }
}

// --- stream helpers ----------------------------------------------------------

/// The `std::basic_ios` of a stream, for code that reads it by offset.
///
/// # Safety
/// `stream` must be a constructed `std::ostream` or `std::istream`.
pub(crate) unsafe fn ios_of(stream: *mut u8) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { (&raw mut *ios(stream)).cast() }
}

/// `os << std::setw(w)`.
///
/// # Safety
/// `os` must be a constructed `std::ostream`.
pub(crate) unsafe fn set_width(os: *mut u8, w: i64) {
    // SAFETY: same contract.
    unsafe { ios(os) }.set_width(w);
}

/// Replaces the format flags in `mask`, as `std::hex` does.
///
/// # Safety
/// `os` must be a constructed `std::ostream`.
pub(crate) unsafe fn set_flags_field(os: *mut u8, mask: u32, value: u32) {
    // SAFETY: same contract.
    unsafe { ios(os) }.set_flags(mask, value);
}

/// `os << std::setfill(c)`.
///
/// # Safety
/// `os` must be a constructed `std::ostream`.
pub(crate) unsafe fn set_fill(os: *mut u8, c: u8) {
    // SAFETY: same contract.
    unsafe { ios(os) }.set_fill(c); // Throws
}

/// `setw(4) << right << setfill('0') << hex << v`.
///
/// # Safety
/// `os` must be a constructed `std::ostream`.
unsafe fn insert_hex4(os: *mut u8, v: u64) {
    // SAFETY: same contract.
    unsafe {
        let ios = ios(os);
        ios.set_width(4);
        ios.set_flags(L::IosFmt_adjustfield, L::IosFmt_right);
        ios.set_fill(b'0'); // Throws
        ios.set_flags(L::IosFmt_basefield, L::IosFmt_hex);
        ostream_insert_ulong(os, v); // Throws
    }
}

// --- the unit ------------------------------------------------------------------

/// `std::ostream& operator<<(std::ostream&, const GlobalKey&)`.
///
/// # Safety
/// `os` must be a constructed `std::ostream`.
#[export_name = "_ZN5realmlsERSoRKNS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn global_key_insert(os: *mut u8, key: &GlobalKey) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        insert_char(os, b'{'); // Throws
        insert_hex4(os, key.hi); // Throws
        insert_char(os, b'-'); // Throws
        insert_hex4(os, key.lo); // Throws
        insert_char(os, b'}'); // Throws
        set_fill(os, b' '); // Throws
        set_width(os, 0);
    }
    os
}

/// `std::string GlobalKey::to_string() const` (sret).
///
/// # Safety
/// `ret` must be writable for a `std::string`, which must stay in place.
#[export_name = "_ZNK5realm9GlobalKey9to_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn global_key_to_string(ret: *mut u8, this: &GlobalKey) -> *mut u8 {
    let mut ss = CxxObj::<OSTRINGSTREAM_WORDS>::new();
    // SAFETY: same contract. The guard has room for the stream, which stays in place.
    unsafe {
        ostringstream_ctor(ss.ptr()); // Throws
        ss.constructed(destroy_ostringstream);
        global_key_insert(ss.ptr().add(L::StdOstringstream_ostream), this); // Throws
        ostringstream_str(ret, ss.ptr()); // Throws
        release_ostringstream_buf(ss.ptr());
    }
    ret
}

/// The value of 1 to 16 hexadecimal digits.
fn parse_hex(digits: &[u8]) -> Option<u64> {
    if !(1..=16).contains(&digits.len()) {
        return None;
    }
    digits.iter().try_fold(0, |value, &c| Some(value << 4 | u64::from(char::from(c).to_digit(16)?)))
}

/// Parses `{hi-lo}`.
fn parse(s: &[u8]) -> Option<GlobalKey> {
    let s = s.strip_prefix(b"{")?.strip_suffix(b"}")?;
    let dash = s.iter().position(|&c| c == b'-')?;
    Some(GlobalKey { hi: parse_hex(&s[..dash])?, lo: parse_hex(&s[dash + 1..])? })
}

#[cold]
fn throw_invalid_object_id() -> ! {
    let msg = b"Invalid object ID.";
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let e = PendingException::new(L::InvalidArgument_SIZE);
        invalid_argument_c1(e.ptr(), L::ErrorCodes_InvalidArgument, msg.len(), msg.as_ptr()); // Throws
        e.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
    }
}

/// `static GlobalKey GlobalKey::from_string(StringData)`.
///
/// # Safety
/// `string` must be readable.
#[export_name = "_ZN5realm9GlobalKey11from_stringENS_10StringDataE"]
pub unsafe extern "C-unwind" fn global_key_from_string(string: StringData) -> GlobalKey {
    // SAFETY: same contract.
    let bytes = unsafe { string.as_bytes() }.unwrap_or_default();
    parse(bytes).unwrap_or_else(|| throw_invalid_object_id())
}

/// `std::istream& operator>>(std::istream&, GlobalKey&)`.
///
/// The C++ `try` encloses the sentry, the reads and `from_string`, and
/// catches `InvalidArgument` only: from `from_string`, or rethrown by the
/// stream when its buffer throws one and `exceptions()` includes badbit.
/// Unwinding destroys the local string before the handler runs.
///
/// # Safety
/// `is` must be a constructed `std::istream`.
#[export_name = "_ZN5realmrsERSiRNS_9GlobalKeyE"]
pub unsafe extern "C-unwind" fn global_key_extract(is: *mut u8, key: &mut GlobalKey) -> *mut u8 {
    // SAFETY: same contract. The string stays in place in its guard. A sentry is one
    // `bool`, which says whether the stream can be read.
    let caught = try_catch_invalid_argument(|| unsafe {
        let mut sentry = [0u8; 8];
        istream_sentry_c1(sentry.as_mut_ptr(), is, false); // Throws
        if sentry[0] != 0 {
            let mut text = StdStringObj::new();
            text.construct(|s| std_string_from_bytes(s, b""));
            let mut c: u8 = 0;
            istream_get(is, &mut c); // Throws
            while !ios(is).fail() {
                string_push_back(text.ptr(), c); // Throws
                if c == b'}' {
                    break;
                }
                istream_get(is, &mut c); // Throws
            }
            *key = parse(text.string().as_bytes()).unwrap_or_else(|| throw_invalid_object_id());
        }
    });
    if caught {
        *key = GlobalKey::DEFAULT;
        // SAFETY: same contract.
        unsafe { ios(is) }.set_state(L::IosState_failbit); // Throws
    }
    is
}

/// `GlobalKey::GlobalKey(Mixed pk)`.
///
/// # Safety
/// `this` must be writable. A string in `pk` must be readable.
#[export_name = "_ZN5realm9GlobalKeyC2ENS_5MixedE"]
pub unsafe extern "C-unwind" fn global_key_from_mixed_c2(this: *mut GlobalKey, pk: MixedArg) {
    // SAFETY: same contract.
    unsafe { this.write(global_key_from_mixed(&pk)) } // Throws
}

/// The complete object constructor, which is the same.
///
/// # Safety
/// As for [`global_key_from_mixed_c2`].
#[export_name = "_ZN5realm9GlobalKeyC1ENS_5MixedE"]
pub unsafe extern "C-unwind" fn global_key_from_mixed_c1(this: *mut GlobalKey, pk: MixedArg) {
    // SAFETY: same contract.
    unsafe { this.write(global_key_from_mixed(&pk)) } // Throws
}

const TYPE_INT: i32 = 0;
const TYPE_STRING: i32 = 2;
const TYPE_OBJECT_ID: i32 = 15;
const TYPE_UUID: i32 = 17;

/// The first 16 bytes of the SHA-1 digest.
fn hashed(bytes: &[u8]) -> GlobalKey {
    let mut digest = [0; 20];
    // SAFETY: `digest` has room for a SHA-1 digest.
    unsafe { sha1(bytes.as_ptr(), bytes.len(), digest.as_mut_ptr()) }; // Throws
    let (words, _) = digest.as_chunks();
    GlobalKey { lo: u64::from_le_bytes(words[0]), hi: u64::from_le_bytes(words[1]) }
}

/// # Safety
/// A string in `pk` must be readable.
unsafe fn global_key_from_mixed(pk: &MixedArg) -> GlobalKey {
    // `m_type` is one more than the type, and 0 for null.
    if pk.m_type == 0 {
        return GlobalKey { lo: 0, hi: 1 };
    }
    match pk.m_type - 1 {
        TYPE_STRING => {
            let string = StringData { data: pk.a as *const u8, size: pk.b as usize };
            // SAFETY: same contract.
            hashed(unsafe { string.as_bytes() }.unwrap_or_default()) // Throws
        }
        TYPE_OBJECT_ID => {
            let mut id = [0u8; 12];
            id[..8].copy_from_slice(&pk.a.to_le_bytes());
            id[8..].copy_from_slice(&(pk.b as u32).to_le_bytes());
            hashed(&id) // Throws
        }
        TYPE_INT => GlobalKey { lo: pk.a, hi: 0 },
        TYPE_UUID => GlobalKey { lo: pk.b, hi: pk.a },
        _ => GlobalKey::DEFAULT,
    }
}
