//! Port of `upstream/src/realm/global_key.cpp`: `GlobalKey`.
//!
//! A key made of two 64-bit halves; the default value has all bits set in both.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::sha_crypto::sha1;
use crate::types::Mixed;

/// `GlobalKey`: the key of an object that all copies of a database agree on.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct GlobalKey {
    lo: u64,
    hi: u64,
}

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
        match pk {
            Mixed::Null => GlobalKey { lo: 0, hi: 1 },
            Mixed::String(text) => hashed(text), // Throws
            Mixed::ObjectId(id) => hashed(&id.0), // Throws
            Mixed::Int(value) => GlobalKey { lo: *value as u64, hi: 0 },
            Mixed::Uuid(id) => {
                let (words, _) = id.0.as_chunks();
                GlobalKey { lo: u64::from_le_bytes(words[1]), hi: u64::from_le_bytes(words[0]) }
            }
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
    let digest = sha1(bytes); // Throws
    let (words, _) = digest.as_chunks();
    GlobalKey { lo: u64::from_le_bytes(words[0]), hi: u64::from_le_bytes(words[1]) }
}
