//! Port of `upstream/src/realm/util/resource_limits.cpp` (the POSIX branch).
//!
//! `map_resource_ident` is the oracle's lookup table; an out-of-range
//! `Resource` maps to 0 (`RLIMIT_CPU`), because `REALM_ASSERT(false)` emits
//! nothing on that path in the oracle object. Failures throw
//! `std::system_error(errno, std::system_category(), "...() failed")`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::file_mapper::throw_std_system_error;

#[repr(C)]
struct Rlimit {
    cur: u64,
    max: u64,
}

unsafe extern "C" {
    safe fn getrlimit(resource: i32, rlim: &mut Rlimit) -> i32;
    safe fn setrlimit(resource: i32, rlim: &Rlimit) -> i32;
}

const RLIM_INFINITY: u64 = u64::MAX;

/// CORE, CPU, DATA, FSIZE, NOFILE, STACK, AS (Linux values).
const IDENTS: [i32; 7] = [4, 0, 2, 1, 7, 3, 9];

fn map_resource_ident(resource: i32) -> i32 {
    usize::try_from(resource).ok().and_then(|i| IDENTS.get(i)).copied().unwrap_or(0)
}

/// Throw `what` with the current `errno`.
#[cold]
fn throw_errno(what: &[u8]) -> ! {
    let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    // SAFETY: the callers' frames may be unwound.
    unsafe { throw_std_system_error(errno, what) }
}

fn read_limits(resource: i32) -> Rlimit {
    let mut limits = Rlimit { cur: 0, max: 0 };
    if getrlimit(map_resource_ident(resource), &mut limits) < 0 {
        throw_errno(b"getrlimit() failed");
    }
    limits
}

/// -1 stands for no limit.
fn from_limit(value: u64) -> i64 {
    if value == RLIM_INFINITY { -1 } else { value as i64 }
}

/// `bool util::system_has_rlimit(Resource) noexcept`
#[export_name = "_ZN5realm4util17system_has_rlimitENS0_8ResourceE"]
pub extern "C" fn system_has_rlimit(_resource: i32) -> bool {
    true
}

/// `long util::get_hard_rlimit(Resource)`
#[export_name = "_ZN5realm4util15get_hard_rlimitENS0_8ResourceE"]
pub extern "C-unwind" fn get_hard_rlimit(resource: i32) -> i64 {
    from_limit(read_limits(resource).max) // Throws
}

/// `long util::get_soft_rlimit(Resource)`
#[export_name = "_ZN5realm4util15get_soft_rlimitENS0_8ResourceE"]
pub extern "C-unwind" fn get_soft_rlimit(resource: i32) -> i64 {
    from_limit(read_limits(resource).cur) // Throws
}

/// `void util::set_soft_rlimit(Resource, long)`
#[export_name = "_ZN5realm4util15set_soft_rlimitENS0_8ResourceEl"]
pub extern "C-unwind" fn set_soft_rlimit(resource: i32, value: i64) {
    let mut limits = read_limits(resource); // Throws
    limits.cur = u64::try_from(value).unwrap_or(RLIM_INFINITY);
    if setrlimit(map_resource_ident(resource), &limits) < 0 {
        throw_errno(b"setrlimit() failed");
    }
}
