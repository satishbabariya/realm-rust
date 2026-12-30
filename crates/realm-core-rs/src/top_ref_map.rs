//! `TopRefMap`: the versions of a file that a transaction can still read, by version number.

#![forbid(unsafe_code)]

use crate::rb_tree::RbTree;

/// `VersionInfo`: what the file has for a version. C++ also has the reachable blocks, which only a debug check that is
/// not compiled in uses.
pub(crate) struct VersionInfo {
    pub(crate) top_ref: u64,
    pub(crate) logical_file_size: u64,
}

/// `std::pair<const uint64_t, VersionInfo>`
pub(crate) struct Version {
    pub(crate) number: u64,
    pub(crate) info: VersionInfo,
}

/// `std::map<uint_fast64_t, VersionInfo>`
pub(crate) type TopRefMap = RbTree<Version>;

impl TopRefMap {
    /// `emplace(number, VersionInfo{top_ref, logical_file_size})`
    pub(crate) fn add_version(&mut self, number: u64, top_ref: u64, logical_file_size: u64) {
        let info = VersionInfo { top_ref, logical_file_size };
        self.insert_unique(|version| version.number.cmp(&number), || Version { number, info }); // Throws
    }

    /// `begin()->first`. The map must have a version.
    pub(crate) fn oldest_version(&self) -> u64 {
        self.iter().next().expect("the newest version is always reachable").number
    }
}
