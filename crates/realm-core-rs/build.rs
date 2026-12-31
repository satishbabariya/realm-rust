//! Exposes the oracle's `__FILE__` prefix to the crate.
//!
//! `REALM_TERMINATE` messages begin with `__FILE__:__LINE__`. CMake compiles
//! each upstream TU by its absolute path, so the oracle prints
//! `<repo>/upstream/src/realm/...`, unless the compiler runs under ccache with
//! `CCACHE_BASEDIR` (as CI does). ccache then rewrites paths under that base
//! to be relative to the compile directory, `<repo>/build/<stack>`, and the
//! oracle prints `../../upstream/src/realm/...`. Ported units that terminate
//! must print the same text, so this mirrors both cases. The repo path is
//! derived lexically from this crate's location (`<repo>/crates/realm-core-rs`),
//! as the Makefile's `$(abspath)` derives the path it hands CMake.

use std::path::{Component, Path, PathBuf};

/// `path` relative to `from`, both absolute and lexical (as ccache computes it).
fn relative_to(path: &Path, from: &Path) -> PathBuf {
    let p: Vec<Component> = path.components().collect();
    let f: Vec<Component> = from.components().collect();
    let common = p.iter().zip(f.iter()).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..f.len() {
        out.push("..");
    }
    for c in &p[common..] {
        out.push(c.as_os_str());
    }
    out
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CCACHE_BASEDIR");
    println!("cargo:rerun-if-env-changed=CMAKE_CXX_COMPILER_LAUNCHER");

    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let repo = manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("crate lives at <repo>/crates/realm-core-rs");
    let mut src = repo.join("upstream").join("src").join("realm");

    let under_ccache = std::env::var("CMAKE_CXX_COMPILER_LAUNCHER").is_ok_and(|l| l.contains("ccache"));
    if let (true, Some(base)) = (under_ccache, std::env::var_os("CCACHE_BASEDIR")) {
        let base = PathBuf::from(base);
        if !base.as_os_str().is_empty() && src.starts_with(&base) {
            // Every stack compiles in <repo>/build/<stack>, two levels down.
            src = relative_to(&src, &repo.join("build").join("hybrid"));
        }
    }
    println!("cargo:rustc-env=REALM_UPSTREAM_SRC={}", src.display());
}
