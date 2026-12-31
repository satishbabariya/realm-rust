//! The engine of nmdb. Programs use the crate `nmdb`.
//!
//! The comparison with C++ is what decides if a change is right: `make verify` compiles the same modules into the crate
//! `realm-capi`, which has the C API of Realm, and compares the files byte by byte.

// The rules for unsafe code (.claude/rules/unsafe-rust.md) hold for every module.
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]
// An error that nobody looks at is lost. A merge of two changes can bring one in.
#![deny(unused_must_use)]
// Some parts, such as JSON, are only in the C API yet. A build of `realm-capi` still finds what nothing uses.
#![allow(dead_code, unused_imports)]

#[macro_use]
mod names;
include!("modules.rs");
