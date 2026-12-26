//! Port of `upstream/src/realm/version.cpp`.
//!
//! `Version::get_version` formats `major.minor.patch` through a local
//! `std::stringstream`, as the C++ does, so the allocation sequence matches.
//! The other functions are pure and only need the numbers from
//! `version_numbers.hpp` (v14.14.0, no extra) and the build's REALM_DEBUG
//! setting (off in both stacks).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use crate::abi::layout as L;
use crate::cxx::CxxObj;
use crate::to_string::{
    destroy_stringstream, ostream_insert, release_stringstream_buf, stringstream_ctor, stringstream_str,
    Ostream, STRINGSTREAM_WORDS,
};
pub use crate::types::StringData;

const MAJOR: i32 = 14;
const MINOR: i32 = 14;
const PATCH: i32 = 0;
/// `REALM_VERSION_EXTRA`
const EXTRA: StringData = StringData { data: c"".as_ptr().cast(), size: 0 };

extern "C-unwind" {
    #[link_name = "_ZNSolsEi"]
    fn ostream_insert_int(out: *mut Ostream, v: i32) -> *mut Ostream;
}

/// `std::string Version::get_version()`
///
/// # Safety
/// `ret` must be writable for a `std::string`.
#[export_name = "_ZN5realm7Version11get_versionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_version(ret: *mut u8) -> *mut u8 {
    let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
    // SAFETY: `guard` has room for the stream, which stays in place until it is
    // destroyed when this returns or unwinds.
    unsafe {
        stringstream_ctor(ss);
        guard.constructed(destroy_stringstream);
        let os = ss.add(L::StdStringstream_ostream);
        let os = ostream_insert_int(os, MAJOR);
        let os = ostream_insert(os, b".".as_ptr(), 1);
        let os = ostream_insert_int(os, MINOR);
        let os = ostream_insert(os, b".".as_ptr(), 1);
        ostream_insert_int(os, PATCH);
        stringstream_str(ret, ss);
        release_stringstream_buf(ss);
    }
    ret
}

/// `StringData Version::get_extra()`
#[export_name = "_ZN5realm7Version9get_extraEv"]
pub extern "C" fn get_extra() -> StringData {
    EXTRA
}

/// `bool Version::is_at_least(int, int, int, StringData)`
#[export_name = "_ZN5realm7Version11is_at_leastEiiiNS_10StringDataE"]
pub extern "C" fn is_at_least_extra(major: i32, minor: i32, patch: i32, extra: StringData) -> bool {
    match (MAJOR, MINOR, PATCH).cmp(&(major, minor, patch)) {
        Ordering::Less => false,
        Ordering::Greater => true,
        // `!(EXTRA < extra)`. The empty string is less than any that is not empty.
        Ordering::Equal => extra.size == 0,
    }
}

/// `bool Version::is_at_least(int, int, int)`
#[export_name = "_ZN5realm7Version11is_at_leastEiii"]
pub extern "C" fn is_at_least(major: i32, minor: i32, patch: i32) -> bool {
    (MAJOR, MINOR, PATCH) >= (major, minor, patch)
}

/// `bool Version::has_feature(Feature)`
#[export_name = "_ZN5realm7Version11has_featureENS_7FeatureE"]
pub extern "C" fn has_feature(feature: i32) -> bool {
    match feature {
        0 => false, // feature_Debug: REALM_DEBUG is off in both stacks
        1 => true,  // feature_Replication
        _ => false,
    }
}
