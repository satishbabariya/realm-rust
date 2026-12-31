# nmdb

nmdb is a database for apps, written in Rust. It keeps objects, links between them, and queries over them in one file, and it needs no server.

```rust
let person = Class::new("Person")
    .primary_key("id", Type::Int)
    .property(Property::new("name", Type::String).indexed());
let mut realm = Config::new("people.realm").class(person).open()?;

realm.write(|tx| {
    tx.create_with_key("Person", 1)?.set("name", "Ada")?;
    Ok(())
})?;
```

The guide to the Rust crate is in [`crates/nmdb`](crates/nmdb), and [`examples/notes`](examples/notes) is a whole program that uses it.

**It is not finished.** The API will change, it runs only on Linux and macOS, and it is not on crates.io.

## It is independent of Realm

nmdb began as a port of [Realm Core](https://github.com/realm/realm-core) 14.14 from C++ to Rust, and it reads and writes the same files. It is
an independent project: MongoDB, the owner of Realm, does not make, endorse or support it. "Realm" is a trademark of MongoDB, Inc.

Names from Realm are still in the code. The `realm_*` functions are in `crates/realm-capi`, only for the tests that compare them with
the original, and types such as `Realm` stay until the new API replaces them.

## How it is tested

The original in C++ and the port in Rust do the same work, and their files must be the same, byte for byte, except for bytes that nothing uses.
`make verify` checks that, and runs on x86-64 and ARM for each change. [CLAUDE.md](CLAUDE.md) explains the method and the commands, and
[migration/JOURNAL.md](migration/JOURNAL.md) has what was learned on the way.

```
git clone --recurse-submodules https://github.com/satishbabariya/nmdb
cd nmdb
cargo test --release -p nmdb    # the tests of the Rust API
make verify                     # the comparison with C++, which builds Realm Core first
```

## License

Apache License 2.0, as Realm Core. See [LICENSE](LICENSE), [NOTICE](NOTICE) and [THIRD-PARTY-NOTICES](THIRD-PARTY-NOTICES).
