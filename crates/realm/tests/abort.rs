//! An error is no reason for a program to end, also if it is built with `panic = "abort"`.

use std::path::Path;
use std::process::Command;

/// An error that unwinds ends such a program. So far, those for mistakes in a query do not unwind.
#[test]
fn mistakes_in_queries_are_errors_without_unwinding() {
    let directory = std::env::temp_dir().join(format!("realm-abort-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    // Another directory for what is built, because the one of this test has the same names, for programs that unwind.
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("abort");
    let output = Command::new(env!("CARGO"))
        .args(["run", "--release", "--example", "bad_queries", "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .arg("--target-dir")
        .arg(target)
        .arg("--")
        .arg(directory.join("test.realm"))
        .env("CARGO_PROFILE_RELEASE_PANIC", "abort")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert!(output.status.success(), "{}\n{}{}", output.status, text(&output.stdout), text(&output.stderr));
}
