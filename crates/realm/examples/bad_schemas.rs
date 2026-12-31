//! Opens realms with classes that do not fit to the file, and prints the error for each.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use std::path::{Path, PathBuf};

use realm::{Class, Config, Error, Property, Type};

fn note(ty: Type) -> Class {
    Class::new("Note").property(Property::new("text", ty))
}

fn config(path: &Path, version: u64, class: Class) -> Config {
    Config::new(path).schema_version(version).class(class)
}

/// The result must be an error with this message.
fn refuse<T>(what: &str, result: Result<T, Error>, expected: &str) {
    let Err(error) = result else { panic!("{what}: no error") };
    println!("{what}: {error}");
    assert!(error.to_string().contains(expected), "{what}: not '{expected}'");
}

fn main() {
    let directory = PathBuf::from(std::env::args().nth(1).expect("an empty directory"));
    let path = &directory.join("notes");

    let link = Class::new("Note").property(Property::new("author", Type::Link("Person".into())));
    refuse("a link to no class", config(path, 0, link).open(), "Person");
    let key = Class::new("Note").primary_key("id", Type::Double);
    refuse("a key that is a number with a fraction", config(path, 0, key).open(), "primary key");

    let mut realm = config(path, 2, note(Type::String)).open().unwrap();
    refuse("other classes than an open realm", config(path, 2, note(Type::Int)).open(), "Migration is required");
    let two_notes = realm.write(|transaction| {
        for _ in 0..2 {
            transaction.create("Note")?.set("text", "the same")?;
        }
        Ok::<_, Error>(())
    });
    two_notes.unwrap();
    drop(realm);

    refuse("a lower version", config(path, 1, note(Type::String)).open(), "less than last set version 2");
    refuse("a change without a new version", config(path, 2, note(Type::Int)).open(), "Migration is required");

    let twice = Class::new("Note").primary_key("text", Type::String);
    refuse("a key that is there twice", config(path, 3, twice.clone()).open(), "duplicate values");
    let migrated = config(path, 3, twice).migration(|_, _| Ok(()));
    refuse("a key that is there twice after a migration", migrated.open(), "duplicate values");

    let renamed = |class: &'static str, old: &'static str, new: &'static str| {
        let class_with_title = note(Type::String).property(Property::new("title", Type::Int));
        config(path, 3, class_with_title).migration(move |_, new_realm| new_realm.rename_property(class, old, new)).open()
    };
    refuse("a new name in no class", renamed("Nothing", "a", "b"), "does not exist");
    refuse("a new name for no property", renamed("Note", "nothing", "title"), "does not exist");
    refuse("a new name for a property that stays", renamed("Note", "text", "title"), "still exists");

    let other = Class::new("Note").property(Property::new("title", Type::Int));
    let migrated = config(path, 3, other).migration(|_, realm| realm.rename_property("Note", "text", "title"));
    refuse("a new name with another type", migrated.open(), "would change from type");

    let migrated = config(path, 3, note(Type::Int)).migration(|_, realm| realm.create("Nothing").map(drop));
    refuse("an error of the program", migrated.open(), "Nothing");

    // Nothing of that is in the file.
    let realm = config(path, 2, note(Type::String)).open().unwrap();
    assert_eq!(realm.all("Note").unwrap().len(), Ok(2));
}
