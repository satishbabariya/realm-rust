//! Exposes the oracle's `__FILE__` prefix to the crate.
//!
//! `REALM_TERMINATE` messages begin with `__FILE__:__LINE__`, and CMake compiles
//! each upstream TU by its absolute path, so the oracle prints
//! `<repo>/upstream/src/realm/...`. Ported units that terminate print the same
//! text, so the path is derived here from this crate's location in the repo
//! (`<repo>/crates/realm-core-rs`), lexically, as the Makefile's `$(abspath)`
//! derives the path it hands CMake.

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let repo = manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("crate lives at <repo>/crates/realm-core-rs");
    let src = repo.join("upstream").join("src").join("realm");
    println!("cargo:rustc-env=REALM_UPSTREAM_SRC={}", src.display());
    println!("cargo:rerun-if-changed=build.rs");
}
