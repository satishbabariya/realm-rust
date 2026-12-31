//! An error is no reason for a program to end, also if it is built with `panic = "abort"`.

use std::path::Path;
use std::process::Command;

/// Runs an example with an empty directory. An error that unwinds would end it.
fn run_with_abort(example: &str) {
    let directory = std::env::temp_dir().join(format!("realm-abort-{example}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    // Another directory for what is built, because the one of this test has the same names, for programs that unwind.
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("abort");
    let output = Command::new(env!("CARGO"))
        .args(["run", "--release", "--example", example, "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .arg("--target-dir")
        .arg(target)
        .arg("--")
        .arg(&directory)
        .env("CARGO_PROFILE_RELEASE_PANIC", "abort")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&directory).unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    assert!(output.status.success(), "{}\n{}{}", output.status, text(&output.stdout), text(&output.stderr));
}

#[test]
fn mistakes_in_queries_are_errors_without_unwinding() {
    run_with_abort("bad_queries");
}

#[test]
fn files_that_do_not_open_are_errors_without_unwinding() {
    run_with_abort("bad_opens");
}

#[test]
fn classes_that_do_not_fit_are_errors_without_unwinding() {
    run_with_abort("bad_schemas");
}

#[test]
fn values_that_do_not_fit_are_errors_without_unwinding() {
    run_with_abort("bad_writes");
}

#[test]
fn a_full_disk_is_an_error_without_unwinding() {
    run_with_abort("bad_saves");
}

#[test]
fn changes_of_another_process_are_errors_without_unwinding() {
    run_with_abort("bad_updates");
}
