//! Goes to a version that another process has made with other classes, and watches what cannot change. It prints the error for each.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use nmdb::{Class, Config, Database, Property, Type};

fn refuse<T>(what: &str, result: nmdb::Result<T>, expected: &str) {
    match result {
        Ok(_) => panic!("{what}: no error"),
        Err(error) => {
            let message = error.to_string();
            println!("{what}: {:?}: {message}", error.kind());
            assert!(message.contains(expected), "{what}: {message}");
        }
    }
}

fn class(properties: &[(&str, Type)]) -> Class {
    properties
        .iter()
        .fold(Class::new("Note"), |class, (name, value)| class.property(Property::new(*name, value.clone())))
}

/// Opens the file of this example. The second version of the program has other properties.
fn open(path: &Path, change: Option<&str>) -> nmdb::Result<Database> {
    let config = Config::new(path);
    match change {
        None => config.class(class(&[("text", Type::String), ("stars", Type::Int)])).open(),
        Some("removed") => {
            config.schema_version(1).class(class(&[("text", Type::String)])).migration(|_, _| Ok(())).open()
        }
        Some("changed") => {
            let class = class(&[("text", Type::String), ("stars", Type::String)]);
            config.schema_version(1).class(class).migration(|_, _| Ok(())).open()
        }
        Some(other) => panic!("no such change: {other}"),
    }
}

fn change_in_another_process(path: &Path, change: &str) {
    let status = Command::new(std::env::current_exe().unwrap()).arg(path).arg(change).status().unwrap();
    assert!(status.success(), "{status}");
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let directory = PathBuf::from(arguments.next().expect("an empty directory"));
    if let Some(change) = arguments.next() {
        open(&directory, Some(&change))?;
        return Ok(());
    }

    for change in ["removed", "changed"] {
        let path = directory.join(change);
        let mut database = open(&path, None)?;
        database.write(|transaction| transaction.create("Note")?.set("stars", 5).map(drop))?;
        // The other thread, which finds the changes for these, cannot go to the new version either.
        let notes = database.all("Note")?;
        let watch = notes.watch()?;
        change_in_another_process(&path, change);
        std::thread::sleep(Duration::from_millis(200));
        let watch_after = notes.watch()?;
        std::thread::sleep(Duration::from_millis(200));
        refuse("a new version", database.refresh(), "stars");
        drop((watch, watch_after));
        refuse("a transaction", database.begin().map(drop), "stars");
        refuse("a smaller file", database.compact(), "stars");
        // This version is still there.
        assert_eq!(database.all("Note")?.first()?.unwrap().get::<i64>("stars")?, 5);
    }

    let mut database = open(&directory.join("watch"), None)?;
    database.write(|transaction| transaction.create("Note").map(drop))?;
    let frozen = database.freeze()?;
    refuse("changes of frozen objects", frozen.all("Note")?.watch(), "frozen");
    refuse("changes of a frozen object", frozen.all("Note")?.first()?.unwrap().watch(), "frozen");
    let mut transaction = database.begin()?;
    transaction.create("Note")?;
    refuse("changes in a transaction", transaction.all("Note")?.watch(), "write transaction");
    refuse(
        "changes of an object in a transaction",
        transaction.all("Note")?.first()?.unwrap().watch(),
        "write transaction",
    );
    Ok(())
}
