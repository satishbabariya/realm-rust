# nmdb

A database in one file, with objects, links and queries. It is a port of realm-core 14.14 to Rust, and reads and writes the same files as the
SDKs that use realm-core. It is an independent project, which MongoDB, the owner of Realm, does not make or support.

```rust
use nmdb::{Class, Config, Property, Type};

let person = Class::new("Person")
    .primary_key("id", Type::Int)
    .property(Property::new("name", Type::String).indexed());
let mut realm = Config::new("people.realm").class(person).open()?;

realm.write(|tx| {
    tx.create_with_key("Person", 1)?.set("name", "Ada")?;
    Ok(())
})?;

for person in &realm.query("Person", "name BEGINSWITH $0", &["A".into()])? {
    println!("{}", person?.get::<&str>("name")?);
}
```

- The API has no unsafe functions. The compiler rejects a program that uses an object after a write that could have deleted it.
- It has lists, sets, dictionaries, embedded objects, values of any type, text search, migrations, encryption, frozen versions for other
  threads, and notifications of changes.
- It has no sync with a server, and no macros that make a class from a Rust struct.

[`examples/notes`](../../examples/notes) is a whole program with it: notes in the terminal and in the browser.

## How to use it

It is not on crates.io. Until it is, name the repository:

```toml
[dependencies]
nmdb = { git = "https://github.com/satishbabariya/nmdb" }
```

Cargo also downloads the source of realm-core then, because the repository has it for comparison. The build does not need it. A program needs
Linux, OpenSSL 3 with its development files (`libssl-dev`), and the C++ standard library, which the port uses for exceptions.

- **Open a realm where you need it,** such as for each request of a server. A realm is for one thread, and opening it takes microseconds
  if another one has the file open. The file cannot use the space of the version that an open realm shows, so call `refresh` in one that
  stays open for long.
- **A text or a binary value has less than 16 MiB.** Put larger data in several values, or in files of its own.

`cargo doc -p nmdb --open` shows the documentation, and `cargo test --release -p nmdb` runs the tests.
