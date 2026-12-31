//! The C API of Realm (`realm_*`) on the engine of nmdb. Only the comparison with C++ uses it.
//!
//! This crate compiles the modules of `nmdb-core` as its own, so that the C API can use what is private there, and so that
//! `make hybrid` links one object with everything.
//!
//! A unit of realm-core that Rust replaces is in `ported_units.txt`. `make hybrid` checks with the link map that its C++ object is
//! not there.

#![deny(improper_ctypes_definitions)]
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
#![deny(unused_must_use)]

#[macro_use]
mod names;
include!("../../../nmdb/crates/nmdb-core/src/modules.rs");

mod c_api;
mod panic_abort;

/// Entries in `ported_units.txt`, counted at compile time so the probe cannot drift.
const PORTED_UNITS: u32 = {
    let src = include_str!("../ported_units.txt").as_bytes();
    let mut i = 0;
    let mut n = 0u32;
    let mut line_start = true;
    let mut counted = false;
    while i < src.len() {
        let c = src[i];
        if c == b'\n' {
            line_start = true;
            counted = false;
        } else if line_start && (c == b' ' || c == b'\t') {
            // leading whitespace: still at line start
        } else if line_start && c == b'#' {
            line_start = false;
            counted = true; // comment line, never counts
        } else if !counted {
            n += 1;
            counted = true;
            line_start = false;
        } else {
            line_start = false;
        }
        i += 1;
    }
    n
};

/// Presence probe for the hybrid build, and the number of units it serves.
///
/// trace_runner references this under HARNESS_HYBRID, which is what makes ld
/// extract the crate's object (and with it every ported definition) before it
/// reaches librealm.a.
#[no_mangle]
pub extern "C" fn realm_rs_units_ported() -> u32 {
    PORTED_UNITS
}
