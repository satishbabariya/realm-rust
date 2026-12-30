//! Port of `upstream/src/realm/global_key.cpp`: `GlobalKey`.
//!
//! `GlobalKey` is `{ uint64_t m_lo; uint64_t m_hi; }`; the default value is
//! `{-1, -1}`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::sha_crypto::sha1;
use crate::types::{data_type, Mixed};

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
    pub(crate) fn from_mixed(pk: &Mixed) -> GlobalKey {
        let [a, b] = pk.payload();
        match pk.data_type() {
            _ if pk.is_null() => GlobalKey { lo: 0, hi: 1 },
            data_type::STRING => hashed(pk.bytes().unwrap_or_default()), // Throws
            data_type::OBJECT_ID => hashed(&pk.payload_bytes()[..L::ObjectId_SIZE]), // Throws
            data_type::INT => GlobalKey { lo: a, hi: 0 },
            data_type::UUID => GlobalKey { lo: b, hi: a },
            _ => GlobalKey::DEFAULT,
        }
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

/// The first 16 bytes of the SHA-1 digest.
fn hashed(bytes: &[u8]) -> GlobalKey {
    let mut digest = [0; 20];
    // SAFETY: `digest` has room for a SHA-1 digest.
    unsafe { sha1(bytes.as_ptr(), bytes.len(), digest.as_mut_ptr()) }; // Throws
    let (words, _) = digest.as_chunks();
    GlobalKey { lo: u64::from_le_bytes(words[0]), hi: u64::from_le_bytes(words[1]) }
}
