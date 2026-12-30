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
use crate::sha_crypto::sha1;
use crate::types::StringData;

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

}

/// `Mixed`, passed by value in memory (24 bytes, trivially copyable).
#[repr(C)]
pub struct MixedArg {
    m_type: i32,
    _pad: i32,
    a: u64,
    b: u64,
}

// --- the unit ------------------------------------------------------------------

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
