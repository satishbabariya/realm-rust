//! Saves when the disk is full, and prints the error for each kind of it. Then it checks that nothing is lost.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use std::error::Error;
use std::path::PathBuf;
use std::process::Command;

use nmdb::{Class, Config, Property, Realm, Type};

/// The largest file that the program can write here, in blocks of 512 bytes. More is an error, as when the disk is full.
const LIMIT: usize = 4096;

/// Fails with the error of the engine, which it prints.
fn refuse<T>(what: &str, result: Result<T, nmdb::Error>) {
    match result {
        Ok(_) => panic!("{what}: saved"),
        Err(error) => println!("{what}: {:?}: {error}", error.kind()),
    }
}

fn add_notes(realm: &mut Realm, count: usize, len: usize) -> nmdb::Result<()> {
    realm.write(|transaction| {
        for _ in 0..count {
            transaction.create("Note")?.set("text", "x".repeat(len).as_str())?;
        }
        Ok(())
    })
}

/// How many notes there are, for this realm and for one that opens the file anew.
fn check(realm: &mut Realm, config: &Config, expected: usize) {
    assert_eq!(realm.all("Note").unwrap().len().unwrap(), expected);
    add_notes(realm, 1, 1).unwrap();
    realm.refresh().unwrap();
    assert_eq!(config.open().unwrap().all("Note").unwrap().len().unwrap(), expected + 1);
}

fn save(directory: &std::path::Path, key: Option<[u8; 64]>) -> Result<(), Box<dyn Error>> {
    let path = directory.join(if key.is_some() { "secret" } else { "plain" });
    let mut config = Config::new(&path).class(Class::new("Note").property(Property::new("text", Type::String)));
    if let Some(key) = key {
        config = config.encryption_key(key);
    }
    let mut realm = config.open()?;
    add_notes(&mut realm, 10, 100_000)?;

    refuse("a transaction", add_notes(&mut realm, 30, 100_000));
    check(&mut realm, &config, 10);
    refuse("a large value", add_notes(&mut realm, 1, 4_000_000));
    check(&mut realm, &config, 11);
    {
        let mut transaction = realm.begin()?;
        for _ in 0..30 {
            transaction.create("Note")?.set("text", "x".repeat(100_000).as_str())?;
        }
        refuse("a commit", transaction.commit());
    }
    check(&mut realm, &config, 12);
    Ok(())
}

/// A copy and a smaller file need space too. This realm is larger than what the program can write.
fn copy(directory: &std::path::Path) -> Result<(), Box<dyn Error>> {
    let config =
        Config::new(directory.join("large")).class(Class::new("Note").property(Property::new("text", Type::String)));
    let mut realm = config.open()?;
    refuse("a copy", realm.write_copy(directory.join("copy"), None));
    assert!(!directory.join("copy").exists());
    refuse("an encrypted copy", realm.write_copy(directory.join("copy"), Some([7; 64])));
    refuse("a smaller file", realm.compact());
    assert_eq!(realm.all("Note")?.len()?, 40);
    refuse("a transaction in a large file", add_notes(&mut realm, 30, 100_000));
    assert_eq!(realm.all("Note")?.len()?, 40);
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
    add_notes(&mut large, 40, 100_000)?;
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
