//! Opens databases with classes that do not fit to the file, and prints the error for each.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use std::path::{Path, PathBuf};

use nmdb::{Class, Config, Error, Property, Type};

fn note(ty: Type) -> Class {
    Class::new("Note").property(Property::new("text", ty))
}

fn config(path: &Path, version: u64, class: Class) -> Config {
    Config::new(path).schema_version(version).class(class)
}

/// The result must be an error with this message.
fn refuse<T>(what: &str, result: Result<T, Error>, expected: &str) {
    let Err(error) = result else { panic!("{what}: no error") };
    println!("{what}: {:?}: {error}", error.kind());
    assert!(error.to_string().contains(expected), "{what}: not '{expected}'");
}

fn main() {
    let directory = PathBuf::from(std::env::args().nth(1).expect("an empty directory"));
    let path = &directory.join("notes");

    let link = Class::new("Note").property(Property::new("author", Type::Link("Person".into())));
    refuse("a link to no class", config(path, 0, link).open(), "Person");
    let key = Class::new("Note").primary_key("id", Type::Double);
    refuse("a key that is a number with a fraction", config(path, 0, key).open(), "primary key");

    let long = "n".repeat(100);
    let text = || Property::new("text", Type::String);
    refuse("a long name of a class", config(path, 0, Class::new(&long).property(text())).open(), "Name too long");
    let key = Class::new(&long).primary_key("id", Type::Int);
    refuse("a long name of a class with a key", config(path, 0, key).open(), "Name too long");
    let property = Class::new("Note").property(Property::new(&long, Type::Int));
    refuse("a long name of a property", config(path, 0, property).open(), "Name too long");
    let key = Class::new("Note").primary_key(&long, Type::Int);
    refuse("a long name of a key", config(path, 0, key).open(), "Name too long");
    let link = Class::new("Note").property(Property::new(&long, Type::Link("Note".into())));
    refuse("a long name of a link", config(path, 0, link).open(), "Name too long");
    let words = || Property::new("text", Type::Int).full_text();
    refuse("words of a number", config(path, 0, Class::new("Note").property(words())).open(), "Index not supported");

    let mut database = config(path, 2, note(Type::String)).open().unwrap();
    refuse("other classes than an open database", config(path, 2, note(Type::Int)).open(), "Migration is required");
    let two_notes = database.write(|transaction| {
        for _ in 0..2 {
            transaction.create("Note")?.set("text", "the same")?;
        }
        Ok::<_, Error>(())
    });
    two_notes.unwrap();
    drop(database);

    refuse("a lower version", config(path, 1, note(Type::String)).open(), "less than last set version 2");
    refuse("a change without a new version", config(path, 2, note(Type::Int)).open(), "Migration is required");

    let twice = Class::new("Note").primary_key("text", Type::String);
    refuse("a key that is there twice", config(path, 3, twice.clone()).open(), "duplicate values");
    let migrated = config(path, 3, twice).migration(|_, _| Ok(()));
    refuse("a key that is there twice after a migration", migrated.open(), "duplicate values");

    refuse(
        "words of a number in a new version",
        config(path, 3, Class::new("Note").property(words())).open(),
        "Index not",
    );
    let longer = note(Type::String).property(Property::new(&long, Type::Int));
    refuse("a long name in a new version", config(path, 3, longer).open(), "Name too long");
    let embedded = Class::new("Note").embedded().property(text());
    refuse("embedded objects that nothing has", config(path, 3, embedded).open(), "no incoming links");
    let without = config(path, 3, Class::new("Note").property(Property::new("title", Type::Int)));
    let migrated = without.migration({
        let long = long.clone();
        move |_, database| database.rename_property("Note", "text", &long)
    });
    refuse("a long new name", migrated.open(), "does not exist");

    let renamed = |class: &'static str, old: &'static str, new: &'static str| {
        let class_with_title = note(Type::String).property(Property::new("title", Type::Int));
        config(path, 3, class_with_title)
            .migration(move |_, new_database| new_database.rename_property(class, old, new))
            .open()
    };
    refuse("a new name in no class", renamed("Nothing", "a", "b"), "does not exist");
    refuse("a new name for no property", renamed("Note", "nothing", "title"), "does not exist");
    refuse("a new name for a property that stays", renamed("Note", "text", "title"), "still exists");

    let other = Class::new("Note").property(Property::new("title", Type::Int));
    let migrated = config(path, 3, other).migration(|_, database| database.rename_property("Note", "text", "title"));
    refuse("a new name with another type", migrated.open(), "would change from type");

    let migrated = config(path, 3, note(Type::Int)).migration(|_, database| database.create("Nothing").map(drop));
    refuse("an error of the program", migrated.open(), "Nothing");

    // Nothing of that is in the file.
    let database = config(path, 2, note(Type::String)).open().unwrap();
    assert_eq!(database.all("Note").unwrap().len(), Ok(2));
}
