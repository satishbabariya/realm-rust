//! Makes all kinds of mistakes when it reads and writes objects, and prints the error for each.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use std::sync::OnceLock;

use nmdb::{Class, Config, Database, Error, ObjectKey, Property, Transaction, Type, Value};

fn open(path: &str) -> Database {
    let person = Class::new("Person")
        .primary_key("id", Type::Int)
        .property(Property::new("name", Type::String))
        .property(Property::new("picture", Type::Binary).optional())
        .property(Property::new("age", Type::Int).optional())
        .property(Property::new("any", Type::Any))
        .property(Property::new("nicknames", Type::String).list().indexed())
        .property(Property::new("notes", Type::Any).list())
        .property(Property::new("best", Type::Link("Person".into())))
        .property(Property::new("home", Type::Link("Place".into())))
        .property(Property::new("scores", Type::Int).list())
        .property(Property::new("places", Type::Link("Place".into())).list())
        .property(Property::new("tags", Type::String).set())
        .property(Property::new("words", Type::String).dictionary());
    let place = Class::new("Place").embedded().property(Property::new("street", Type::String));
    let note = Class::new("Note").property(Property::new("text", Type::String));
    Config::new(path).class(person).class(place).class(note).open().unwrap()
}

/// The key of an object of a class with a higher number than the classes of the other file.
fn key_of_other_file() -> ObjectKey {
    *OTHER.get().unwrap()
}

static OTHER: OnceLock<ObjectKey> = OnceLock::new();

fn open_other(path: &str) -> ObjectKey {
    let classes = (0..20).map(|number| Class::new(format!("Other{number}")).property(Property::new("a", Type::Int)));
    let mut database = classes.fold(Config::new(path), Config::class).open().unwrap();
    database.write(|transaction| Ok::<_, Error>(transaction.create("Other19")?.key())).unwrap()
}

type Mistake = (&'static str, fn(&mut Transaction) -> Result<(), Error>);

/// The person with the number 1 is there.
const MISTAKES: &[Mistake] = &[
    ("create in no class", |t| t.create("Nothing").map(drop)),
    ("create without the primary key", |t| t.create("Person").map(drop)),
    ("create an embedded object alone", |t| t.create("Place").map(drop)),
    ("create with a primary key that the class has not", |t| t.create_with_key("Note", 1).map(drop)),
    ("create with a primary key of another type", |t| t.create_with_key("Person", "one").map(drop)),
    ("create with null as the primary key", |t| t.create_with_key("Person", Value::Null).map(drop)),
    ("create the same object again", |t| t.create_with_key("Person", 1).map(drop)),
    ("find in a class without a primary key", |t| t.find("Note", 1).map(drop)),
    ("set no property", |t| person(t)?.set("nothing", 1).map(drop)),
    ("set a text to a number", |t| person(t)?.set("name", 1).map(drop)),
    ("set a text to null", |t| person(t)?.set("name", Value::Null).map(drop)),
    ("set a text that is too long", |t| person(t)?.set("name", &"a".repeat(1 << 24)).map(drop)),
    ("set bytes that are too long", |t| person(t)?.set("picture", &vec![0; 1 << 24][..]).map(drop)),
    ("set any value to a text that is too long", |t| person(t)?.set("any", &"a".repeat(1 << 24)).map(drop)),
    ("insert a text that is too long for the index of a list", |t| {
        person(t)?.list("nicknames")?.push(&"a".repeat(1000))
    }),
    ("set the primary key", |t| person(t)?.set("id", 2).map(drop)),
    ("set a list", |t| person(t)?.set("scores", 2).map(drop)),
    ("set a link to a number", |t| person(t)?.set("best", 2).map(drop)),
    ("set a link to an object of another class", |t| {
        let note = t.create("Note")?.key();
        person(t)?.set("best", note).map(drop)
    }),
    ("set a link to an object that is gone", |t| {
        let gone = t.create_with_key("Person", 2)?.key();
        t.delete(gone)?;
        person(t)?.set("any", gone).map(drop)
    }),
    ("set an embedded object to a link", |t| {
        let key = person(t)?.key();
        person(t)?.set("home", key).map(drop)
    }),
    ("create an embedded object for a text", |t| person(t)?.create_embedded("name").map(drop)),
    ("add to a text", |t| person(t)?.add("name", 1).map(drop)),
    ("add to null", |t| person(t)?.add("age", 1).map(drop)),
    ("add to a text of any type", |t| person(t)?.set("any", "text")?.add("any", 1).map(drop)),
    ("get a number as a text", |t| person(t)?.get::<&str>("id").map(drop)),
    ("get a list as a number", |t| person(t)?.get::<i64>("scores").map(drop)),
    ("get the list of a text", |t| person(t)?.list("name").map(drop)),
    ("get the dictionary of a list", |t| person(t)?.dictionary("scores").map(drop)),
    ("get from an empty list", |t| person(t)?.view().list("scores")?.get::<i64>(0).map(drop)),
    ("insert behind the end", |t| person(t)?.list("scores")?.insert(1, 1)),
    ("set behind the end", |t| person(t)?.list("scores")?.set(0, 1)),
    ("remove behind the end", |t| person(t)?.list("scores")?.remove(0)),
    ("push a text to numbers", |t| person(t)?.list("scores")?.push("one")),
    ("push null to numbers", |t| person(t)?.list("scores")?.push(Value::Null)),
    ("push an embedded object to numbers", |t| person(t)?.list("scores")?.push_embedded().map(drop)),
    ("insert an embedded object behind the end", |t| person(t)?.list("places")?.insert_embedded(5).map(drop)),
    ("insert a number in a set of texts", |t| person(t)?.set_of("tags")?.insert(1).map(drop)),
    ("insert a text that is too long in a set", |t| person(t)?.set_of("tags")?.insert(&"a".repeat(1 << 24)).map(drop)),
    ("insert a number in a dictionary of texts", |t| person(t)?.dictionary("words")?.insert("a", 1).map(drop)),
    ("insert bytes that are too long in a list", |t| person(t)?.list("notes")?.push(&vec![0; 1 << 24][..])),
    ("insert with a key that has a dot", |t| person(t)?.dictionary("words")?.insert("a.b", "c").map(drop)),
    ("insert with a key that starts with a dollar", |t| person(t)?.dictionary("words")?.insert("$a", "c").map(drop)),
    ("get an object of a class that the file has not", |t| t.get(key_of_other_file()).map(drop)),
    ("delete an object of a class that the file has not", |t| t.delete(key_of_other_file()).map(drop)),
    ("set a link to a class that the file has not", |t| person(t)?.set("any", key_of_other_file()).map(drop)),
    ("insert a link to a class that the file has not", |t| person(t)?.list("notes")?.push(key_of_other_file())),
    ("get the object behind the end", |t| t.all("Person")?.get(5).map(drop)),
    ("get the sum of texts", |t| t.all("Person")?.sum::<i64>("name").map(drop)),
    ("get the largest of links", |t| t.all("Person")?.max::<i64>("best").map(drop)),
    ("get the average of no property", |t| t.all("Person")?.average::<f64>("nothing").map(drop)),
];

fn person<'t>(transaction: &'t mut Transaction) -> Result<nmdb::ObjectMut<'t>, Error> {
    transaction.find_or_create("Person", 1).map(|(person, _)| person)
}

fn main() {
    let directory = std::env::args().nth(1).expect("an empty directory");
    let only = std::env::args().nth(2).and_then(|number| number.parse::<usize>().ok());
    OTHER.set(open_other(&format!("{directory}/other.nmdb"))).unwrap();
    let mut database = open(&format!("{directory}/writes.nmdb"));
    database.write(|transaction| person(transaction).map(drop)).unwrap();
    let mut wrong = 0;
    for (number, (what, mistake)) in MISTAKES.iter().enumerate() {
        if only.is_some_and(|only| only != number) {
            continue;
        }
        // The last line says what ended the program.
        println!("{what}");
        match database.write(|transaction| mistake(transaction)) {
            Err(error) => println!("    {:?}: {error}", error.kind()),
            Ok(()) => {
                println!("    WRONG, no error");
                wrong += 1;
            }
        }
    }
    assert_eq!(wrong, 0);
    assert_eq!(database.all("Person").unwrap().len(), Ok(1));
}
