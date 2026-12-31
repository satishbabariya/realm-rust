//! Saves when the disk is full, and prints the error for each kind of it. Then it checks that nothing is lost.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use std::error::Error;
use std::path::PathBuf;
use std::process::Command;

use nmdb::{Class, Config, Database, Property, Type};

/// The largest file that the program can write here, in blocks of 512 bytes, or of 1024 for the shell of macOS. More is an error,
/// as when the disk is full.
const LIMIT: usize = 8192;

/// Fails with the error of the engine, which it prints.
fn refuse<T>(what: &str, result: Result<T, nmdb::Error>) {
    match result {
        Ok(_) => panic!("{what}: saved"),
        Err(error) => println!("{what}: {:?}: {error}", error.kind()),
    }
}

fn add_notes(database: &mut Database, count: usize, len: usize) -> nmdb::Result<()> {
    database.write(|transaction| {
        for _ in 0..count {
            transaction.create("Note")?.set("text", "x".repeat(len).as_str())?;
        }
        Ok(())
    })
}

/// How many notes there are, for this database and for one that opens the file anew.
fn check(database: &mut Database, config: &Config, expected: usize) {
    assert_eq!(database.all("Note").unwrap().len().unwrap(), expected);
    add_notes(database, 1, 1).unwrap();
    database.refresh().unwrap();
    assert_eq!(config.open().unwrap().all("Note").unwrap().len().unwrap(), expected + 1);
}

fn save(directory: &std::path::Path, key: Option<[u8; 64]>) -> Result<(), Box<dyn Error>> {
    let path = directory.join(if key.is_some() { "secret" } else { "plain" });
    let mut config = Config::new(&path).class(Class::new("Note").property(Property::new("text", Type::String)));
    if let Some(key) = key {
        config = config.encryption_key(key);
    }
    let mut database = config.open()?;
    add_notes(&mut database, 10, 100_000)?;

    refuse("a transaction", add_notes(&mut database, 90, 100_000));
    check(&mut database, &config, 10);
    refuse("a large value", add_notes(&mut database, 1, 10_000_000));
    check(&mut database, &config, 11);
    {
        let mut transaction = database.begin()?;
        for _ in 0..90 {
            transaction.create("Note")?.set("text", "x".repeat(100_000).as_str())?;
        }
        refuse("a commit", transaction.commit());
    }
    check(&mut database, &config, 12);
    Ok(())
}

/// A copy and a smaller file need space too. This database is larger than what the program can write.
fn copy(directory: &std::path::Path) -> Result<(), Box<dyn Error>> {
    let config =
        Config::new(directory.join("large")).class(Class::new("Note").property(Property::new("text", Type::String)));
    let mut database = config.open()?;
    refuse("a copy", database.write_copy(directory.join("copy"), None));
    assert!(!directory.join("copy").exists());
    refuse("an encrypted copy", database.write_copy(directory.join("copy"), Some([7; 64])));
    refuse("a smaller file", database.compact());
    assert_eq!(database.all("Note")?.len()?, 120);
    refuse("a transaction in a large file", add_notes(&mut database, 90, 100_000));
    assert_eq!(database.all("Note")?.len()?, 120);
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let directory = PathBuf::from(arguments.next().expect("an empty directory"));
    if arguments.next().is_some() {
        save(&directory, None)?;
        save(&directory, Some([7; 64]))?;
        return copy(&directory);
    }

    let mut large = Config::new(directory.join("large"))
        .class(Class::new("Note").property(Property::new("text", Type::String)))
        .open()?;
    add_notes(&mut large, 120, 100_000)?;
    drop(large);
    // Without the signal, a write after the limit is an error.
    let script = format!("trap '' XFSZ; ulimit -f {LIMIT}; exec \"$@\"");
    let status = Command::new("sh")
        .args(["-c", &script, "sh"])
        .arg(std::env::current_exe()?)
        .arg(&directory)
        .arg("limited")
        .status()?;
    assert!(status.success(), "{status}");
    Ok(())
}
