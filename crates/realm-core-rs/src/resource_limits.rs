//! Port of `upstream/src/realm/util/resource_limits.cpp` (the POSIX branch).
//!
//! `map_resource_ident` is the oracle's lookup table; an out-of-range
//! `Resource` maps to 0 (`RLIMIT_CPU`), because `REALM_ASSERT(false)` emits
//! nothing on that path in the oracle object. Failures throw
//! `std::system_error(errno, std::system_category(), "...() failed")`.

use crate::file_mapper::throw_std_system_error;

#[repr(C)]
struct Rlimit {
    cur: u64,
    max: u64,
}

extern "C" {
    fn getrlimit(resource: i32, rlim: *mut Rlimit) -> i32;
    fn setrlimit(resource: i32, rlim: *const Rlimit) -> i32;
    fn __errno_location() -> *mut i32;
}

const RLIM_INFINITY: u64 = u64::MAX;

/// CORE, CPU, DATA, FSIZE, NOFILE, STACK, AS (Linux values).
const IDENTS: [i32; 7] = [4, 0, 2, 1, 7, 3, 9];

fn map_resource_ident(resource: i32) -> i32 {
    if (resource as u32) < 7 {
        IDENTS[resource as usize]
    } else {
        0
    }
}

unsafe fn get_rlimit(resource: i32, hard: bool) -> i64 {
    let r = map_resource_ident(resource);
    let mut lim = Rlimit { cur: 0, max: 0 };
    if getrlimit(r, &mut lim) < 0 {
        throw_std_system_error(*__errno_location(), b"getrlimit() failed");
    }
    let value = if hard { lim.max } else { lim.cur };
    if value == RLIM_INFINITY {
        -1
    } else {
        value as i64
    }
}

unsafe fn set_rlimit(resource: i32, value: i64, hard: bool) {
    let r = map_resource_ident(resource);
    let mut lim = Rlimit { cur: 0, max: 0 };
    if getrlimit(r, &mut lim) < 0 {
        throw_std_system_error(*__errno_location(), b"getrlimit() failed");
    }
    let v = if value < 0 { RLIM_INFINITY } else { value as u64 };
    if hard {
        lim.max = v;
    } else {
        lim.cur = v;
    }
    if setrlimit(r, &lim) < 0 {
        throw_std_system_error(*__errno_location(), b"setrlimit() failed");
    }
}

/// `bool util::system_has_rlimit(Resource) noexcept`
#[export_name = "_ZN5realm4util17system_has_rlimitENS0_8ResourceE"]
pub extern "C" fn system_has_rlimit(_resource: i32) -> bool {
    true
}

/// `long util::get_hard_rlimit(Resource)`
#[export_name = "_ZN5realm4util15get_hard_rlimitENS0_8ResourceE"]
pub unsafe extern "C-unwind" fn get_hard_rlimit(resource: i32) -> i64 {
    get_rlimit(resource, true)
}

/// `long util::get_soft_rlimit(Resource)`
#[export_name = "_ZN5realm4util15get_soft_rlimitENS0_8ResourceE"]
pub unsafe extern "C-unwind" fn get_soft_rlimit(resource: i32) -> i64 {
    get_rlimit(resource, false)
}

/// `void util::set_soft_rlimit(Resource, long)`
#[export_name = "_ZN5realm4util15set_soft_rlimitENS0_8ResourceEl"]
pub unsafe extern "C-unwind" fn set_soft_rlimit(resource: i32, value: i64) {
    set_rlimit(resource, value, false)
}
