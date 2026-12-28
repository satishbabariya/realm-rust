//! `TopRefMap`: the versions of a file that a transaction can still read, by version number.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;

use crate::abi::layout as L;
use crate::libstdcxx::{Movable, StdVec};
use crate::rb_tree::RbTree;

/// `VersionInfo`: what the file has for a version.
#[repr(C)]
pub(crate) struct VersionInfo {
    pub(crate) top_ref: u64,
    pub(crate) logical_file_size: u64,
    /// Only the group writer uses these, in a debug check that is not compiled in.
    reachable_blocks: StdVec<(u64, u64)>,
}
const _: () = {
    assert!(size_of::<VersionInfo>() == L::VersionInfo_SIZE);
    assert!(offset_of!(VersionInfo, top_ref) == L::VersionInfo_top_ref);
    assert!(offset_of!(VersionInfo, logical_file_size) == L::VersionInfo_logical_file_size);
    assert!(offset_of!(VersionInfo, reachable_blocks) == L::VersionInfo_reachable_blocks);
};

/// `std::pair<const uint64_t, VersionInfo>`
#[repr(C)]
pub(crate) struct Version {
    pub(crate) number: u64,
    pub(crate) info: VersionInfo,
}
const _: () = assert!(size_of::<Version>() + L::RbNode_value == L::RbNodeVersionInfo_SIZE);
// SAFETY: no field points into the object.
unsafe impl Movable for Version {}

/// `std::map<uint_fast64_t, VersionInfo>`
pub(crate) type TopRefMap = RbTree<Version>;

impl TopRefMap {
    /// The destructor of a value of the map.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    pub(crate) unsafe fn destroy_version(this: *mut Version) {
        // SAFETY: same contract.
        unsafe { (*this).info.reachable_blocks.free() }
    }

    /// `emplace(number, VersionInfo{top_ref, logical_file_size})`
    ///
    /// # Safety
    /// `this` must be constructed.
    pub(crate) unsafe fn add_version(this: *mut Self, number: u64, top_ref: u64, logical_file_size: u64) {
        let info = VersionInfo { top_ref, logical_file_size, reachable_blocks: StdVec::EMPTY };
        // SAFETY: same contract. `write` constructs the value.
        unsafe {
            Self::emplace(this, |version| version.number.cmp(&number), |new| new.write(Version { number, info })); // Throws
        }
    }

    /// `begin()->first`. The map must have a version.
    pub(crate) fn oldest_version(&self) -> u64 {
        self.iter().next().expect("the newest version is always reachable").number
    }
}
