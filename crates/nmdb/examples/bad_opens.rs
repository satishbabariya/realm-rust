//! Opens files that cannot be opened, for all kinds of reasons, and prints the error for each.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use std::fs;
use std::path::{Path, PathBuf};

use nmdb::{Class, Config, Property, Type};

fn config(path: impl AsRef<Path>) -> Config {
    Config::new(path).class(Class::new("Note").property(Property::new("text", Type::String)))
}

/// Opens it, which must fail with this message.
fn refuse(what: &str, config: &Config, expected: &str) {
    match config.open() {
        Ok(_) => panic!("{what}: opened"),
        Err(error) => {
            let message = error.to_string();
            println!("{what}: {:?}: {}", error.kind(), message.lines().next().unwrap_or_default());
            assert!(message.contains(expected), "{what}: {message}");
        }
    }
}

fn main() {
    let directory = PathBuf::from(std::env::args().nth(1).expect("an empty directory"));
    let path = |name: &str| directory.join(name);
    let (key, other_key) = ([7; 64], [8; 64]);

    drop(config(path("plain")).open().unwrap());
    drop(config(path("secret")).encryption_key(key).open().unwrap());
    let plain = fs::read(path("plain")).unwrap();

    refuse("a missing directory", &config(path("missing/database")), "parent directory does not exist");
    refuse("a file as the directory", &config(path("plain/database")), "not a directory");
    fs::create_dir(path("directory")).unwrap();
    refuse("a directory", &config(path("directory")), "Is a directory");

    refuse("another key", &config(path("secret")).encryption_key(other_key), "decryption failed");
    refuse("no key", &config(path("secret")), "invalid mnemonic");
    // What it says depends on the size of the file, and that on the size of the pages in memory.
    refuse("a key for a plain file", &config(path("plain")).encryption_key(key), "crypt");
    refuse("a key for a file in memory", &config(path("memory")).in_memory().encryption_key(key), "not supported");

    fs::write(path("text"), "This is not a database. ".repeat(80)).unwrap();
    refuse("a text", &config(path("text")), "invalid mnemonic");
    fs::write(path("odd"), "text").unwrap();
    refuse("a short text", &config(path("odd")), "too small");
    fs::write(path("short"), &plain[..64]).unwrap();
    refuse("a file without its end", &config(path("short")), "outside of the file");
    let mut broken = plain.clone();
    let slot = usize::from(broken[23] & 1);
    broken[slot * 8] = 24;
    broken[slot * 8 + 1..(slot + 1) * 8].fill(0);
    fs::write(path("broken"), &broken).unwrap();
    refuse("a wrong position of the data", &config(path("broken")), "Invalid top array");
    let mut future = plain.clone();
    future[20 + slot] = 200;
    fs::write(path("future"), &future).unwrap();
    refuse("a file of a later version", &config(path("future")), "unsupported version");

    let open = config(path("plain")).open().unwrap();
    refuse(
        "other settings than another database",
        &config(path("plain")).encryption_key(key),
        "different encryption key",
    );
    refuse("another version", &config(path("plain")).schema_version(9), "different schema version");
    drop(open);
    config(path("plain")).open().unwrap();
    config(path("secret")).encryption_key(key).open().unwrap();
}
