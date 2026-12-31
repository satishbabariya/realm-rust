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
    #[cfg(feature = "external")]
    build_external(&repo.join("upstream").join("src"));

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

/// Compiles the sources that the CMake targets `Bid` and `s2geometry` have.
#[cfg(feature = "external")]
fn build_external(src: &Path) {
    let external = src.join("external");
    let bid = external.join("IntelRDFPMathLib20U2");
    let s2 = external.join("s2");
    println!("cargo:rerun-if-changed={}", external.display());

    let mut build = cc::Build::new();
    build.warnings(false).files(sources(&bid, ".c")).compile("realm_bid128");

    // CMake writes these headers, which S2 includes for its assertions. Those are off, as in the hybrid.
    let generated = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::create_dir_all(generated.join("realm/util")).expect("a directory in OUT_DIR");
    let version = "#define REALM_VERSION_MAJOR 14\n#define REALM_VERSION_MINOR 14\n#define REALM_VERSION_PATCH 0\n\
                   #define REALM_VERSION_EXTRA \"\"\n#define REALM_VERSION_STRING \"14.14.0\"\n";
    for (name, text) in [("util/config.h", "#define REALM_MAX_BPNODE_SIZE 1000\n"), ("version_numbers.hpp", version)] {
        std::fs::write(generated.join("realm").join(name), text).expect("a file in OUT_DIR");
    }

    let mut build = cc::Build::new();
    build.cpp(true).std("c++20").warnings(false).flag_if_supported("-w");
    build.define("NDEBUG", None).include(&generated).include(src).include(&external).include(&s2).files(sources(&s2, ".cc")).compile("realm_s2");

    // OpenSSL, for encrypted files
    println!("cargo:rustc-link-lib=crypto");
}

/// The files that the `CMakeLists.txt` in `directory` names and that end with `extension`.
#[cfg(feature = "external")]
fn sources(directory: &Path, extension: &str) -> Vec<PathBuf> {
    let list = directory.join("CMakeLists.txt");
    let text = std::fs::read_to_string(&list).unwrap_or_else(|error| {
        panic!("cannot read {}: {error}. Run `git submodule update --init --recursive`.", list.display())
    });
    text.split_whitespace().filter(|name| name.ends_with(extension)).map(|name| directory.join(name)).collect()
}
