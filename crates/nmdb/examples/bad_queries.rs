//! Gives queries with all kinds of mistakes to a database, and prints the error for each.
//!
//! `tests/abort.rs` runs this built with `panic = "abort"`: there, an error that unwinds ends the program.

use nmdb::{Class, Config, Database, Error, Property, Type, Value};

/// Queries with a mistake, and a part of the message.
const QUERIES: &[(&str, &str)] = &[
    ("name ===", "syntax error"),
    ("", "syntax error"),
    ("nothing == 1", "has no property"),
    ("best.nothing == 1", "has no property"),
    ("name.length == 1", "has no property"),
    ("name == 1", "Unsupported comparison"),
    ("name > 'a' && age == 'old'", "Unsupported comparison"),
    ("1 == 1", "Cannot compare two constants"),
    ("friends == NULL", "Cannot compare linklist"),
    ("best > NULL", "Unsupported operator"),
    ("age IN 5", "must contain a list"),
    ("name BEGINSWITH 5", "Unsupported comparison"),
    ("age BETWEEN {1, NULL}", "null"),
    ("age + name == 1", "Cannot perform"),
    ("name TEXT 'word'", "fulltext index"),
    ("best.name TEXT 'word'", "fulltext index"),
    ("friends.@sum.name == 1", "aggregate"),
    ("friends.@max.nothing == 1", "aggregate"),
    ("name == B64\"a===\"", "base64"),
    ("born == 1850-01-01@00:00:00", "1900"),
    ("born == T5:-1", "timestamp"),
    ("best == obj('Nothing', 1)", "Unknown object type"),
    ("best geoWithin geoCircle([0, 0], 1)", "wrong format"),
    ("place geoWithin geoPolygon({[0, 0], [1, 0], [1, 1], [0, 1]})", "Invalid region"),
    ("place geoWithin $1", "Request for argument"),
    ("name == $1", "Request for argument"),
    ("name == $K0", "Expected a string"),
    ("name.@type == 'nothing'", "type"),
    ("name.@type IN {'string', 'nothing'}", "type"),
    ("SUBQUERY(friends, $x, $x.nothing == 1).@count > 0", "has no property"),
    ("TRUEPREDICATE SORT(nothing ASC)", "No property"),
    ("TRUEPREDICATE DISTINCT(best.nothing)", "No property"),
];

fn open(path: &str) -> Result<Database, Error> {
    let person = Class::new("Person")
        .primary_key("id", Type::Int)
        .property(Property::new("name", Type::String))
        .property(Property::new("age", Type::Int).optional())
        .property(Property::new("born", Type::Timestamp).optional())
        .property(Property::new("best", Type::Link("Person".into())))
        .property(Property::new("friends", Type::Link("Person".into())).list())
        .property(Property::new("place", Type::Link("Place".into())));
    let place = Class::new("Place")
        .embedded()
        .property(Property::new("type", Type::String))
        .property(Property::new("coordinates", Type::Double).list());
    Config::new(path).class(person).class(place).open()
}

fn main() {
    let directory = std::env::args().nth(1).expect("an empty directory");
    let database = open(&format!("{directory}/queries.nmdb")).expect("the database opens");
    let mut wrong = 0;
    for (query, part) in QUERIES {
        // The last line says which query ended the program.
        println!("{query}");
        match database.query("Person", query, &[Value::Int(1)]) {
            Err(error) if error.to_string().contains(part) => println!("    {:?}: {error}", error.kind()),
            Err(error) => {
                println!("    WRONG, no '{part}' in: {error}");
                wrong += 1;
            }
            Ok(_) => {
                println!("    WRONG, no error");
                wrong += 1;
            }
        }
    }
    println!("{} errors, {wrong} wrong", QUERIES.len());
    assert_eq!(wrong, 0);
}
