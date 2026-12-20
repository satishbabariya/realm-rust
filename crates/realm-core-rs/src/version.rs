//! Port of `upstream/src/realm/version.cpp`.
//!
//! `Version::get_version` formats `major.minor.patch` through a local
//! `std::stringstream`, as the C++ does, so the allocation sequence matches.
//! The other functions are pure and only need the numbers from
//! `version_numbers.hpp` (v14.14.0, no extra) and the build's REALM_DEBUG
//! setting (off in both stacks).

use crate::abi::layout as L;
use crate::cxx::CxxObj;
use crate::to_string::{
    destroy_stringstream, ostream_insert, release_stringstream_buf, stringstream_ctor, stringstream_str,
    Ostream, STRINGSTREAM_WORDS,
};

const MAJOR: i32 = 14;
const MINOR: i32 = 14;
const PATCH: i32 = 0;
/// `REALM_VERSION_EXTRA`
static EXTRA: [u8; 1] = [0];

/// `realm::StringData` passed and returned in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringData {
    pub data: *const u8,
    pub size: usize,
}
const _: () = assert!(core::mem::size_of::<StringData>() == L::StringData_SIZE);

extern "C-unwind" {
    #[link_name = "_ZNSolsEi"]
    fn ostream_insert_int(out: *mut Ostream, v: i32) -> *mut Ostream;
}

/// `std::string Version::get_version()`
#[export_name = "_ZN5realm7Version11get_versionB5cxx11Ev"]
pub unsafe extern "C-unwind" fn get_version(ret: *mut u8) -> *mut u8 {
    let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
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
    ret
    // ss is destroyed here (or during unwinding).
}

/// `StringData Version::get_extra()`
#[export_name = "_ZN5realm7Version9get_extraEv"]
pub extern "C" fn get_extra() -> StringData {
    StringData { data: EXTRA.as_ptr(), size: 0 }
}

/// `StringData::operator<` (lexicographic on signed `char`).
unsafe fn string_less(a: StringData, b: StringData) -> bool {
    let n = a.size.min(b.size);
    for i in 0..n {
        let x = *a.data.add(i) as i8;
        let y = *b.data.add(i) as i8;
        if x != y {
            return x < y;
        }
    }
    a.size < b.size
}

/// `bool Version::is_at_least(int, int, int, StringData)`
#[export_name = "_ZN5realm7Version11is_at_leastEiiiNS_10StringDataE"]
pub unsafe extern "C" fn is_at_least_extra(major: i32, minor: i32, patch: i32, extra: StringData) -> bool {
    if MAJOR < major {
        return false;
    }
    if MAJOR > major {
        return true;
    }
    if MINOR < minor {
        return false;
    }
    if MINOR > minor {
        return true;
    }
    if PATCH > patch {
        return true;
    }
    if PATCH < patch {
        return false;
    }
    !string_less(get_extra(), extra)
}

/// `bool Version::is_at_least(int, int, int)`
#[export_name = "_ZN5realm7Version11is_at_leastEiii"]
pub unsafe extern "C" fn is_at_least(major: i32, minor: i32, patch: i32) -> bool {
    is_at_least_extra(major, minor, patch, StringData { data: EXTRA.as_ptr(), size: 0 })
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
