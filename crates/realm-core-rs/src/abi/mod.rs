//! What is left of the layouts of C++.
//!
//! `layout.rs` has the numbers that the file format, the C API and the C++ standard library decide.
//! `migration/checks/layout/layout_probe.cpp` prints it with the flags of the oracle, and `make layout-check` fails if it does not
//! match this compiler.

#[allow(non_upper_case_globals, dead_code)]
pub mod layout;

pub mod decimal;
pub mod vtable;
