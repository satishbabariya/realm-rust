//! nmdb is a database in one file, with objects, links and queries. It reads and writes the files of Realm, but is an independent project.
//!
//! What reads a database borrows it, and what changes it needs it alone. So the compiler rules out what other SDKs check when the
//! program runs: an object that is used after a write that could have deleted it, or a text that is not in the file any more.
//!
//! ```no_run
//! use nmdb::{Class, Config, Property, Type};
//!
//! # fn main() -> nmdb::Result<()> {
//! let person = Class::new("Person")
//!     .primary_key("id", Type::Int)
//!     .property(Property::new("name", Type::String).indexed())
//!     .property(Property::new("friends", Type::Link("Person".into())).list());
//! let mut database = Config::new("people.nmdb").class(person).open()?;
//!
//! database.write(|tx| {
//!     tx.create_with_key("Person", 1)?.set("name", "Ada")?;
//!     Ok(())
//! })?;
//!
//! for person in &database.query("Person", "name BEGINSWITH $0 SORT(name ASC)", &["A".into()])? {
//!     println!("{}", person?.get::<&str>("name")?);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! A property of [`Type::Any`] can have a list or a dictionary as its value, and these can have others in them:
//!
//! ```no_run
//! # fn f(database: &mut nmdb::Database) -> nmdb::Result<()> {
//! database.write(|tx| {
//!     let mut page = tx.create("Page")?;
//!     let mut content = page.set_dictionary("content")?;
//!     content.insert("title", "Rust")?;
//!     content.insert_list("authors")?.push("Ada")?;
//!     Ok::<_, nmdb::Error>(())
//! })?;
//! let pages = database.query("Page", "content.authors[0] == 'Ada'", &[])?;
//! # Ok(())
//! # }
//! ```
//!
//! A program that shows data can ask for what changed since the last time. The changes of other threads and processes are in it too:
//!
//! ```no_run
//! # fn f(database: &mut nmdb::Database) -> nmdb::Result<()> {
//! let mut watch = database.query("Person", "TRUEPREDICATE SORT(name ASC)", &[])?.watch()?;
//! database.changed().wait(std::time::Duration::from_secs(60))?; // or `database.changed().await?`
//! database.refresh()?;
//! for changes in watch.changes() {
//!     println!("new rows: {:?}, rows that are gone: {:?}", changes.insertions, changes.deletions);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! An [`Error`] has a kind, so that a program can decide what to do:
//!
//! ```no_run
//! # fn f(config: nmdb::Config) -> nmdb::Result<()> {
//! match config.open() {
//!     Ok(database) => println!("{} people", database.all("Person")?.len()?),
//!     Err(error) if error.kind() == nmdb::ErrorKind::WrongKey => println!("This is not the right password."),
//!     Err(error) => return Err(error),
//! }
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

pub use nmdb_core::api::*;

/// What the compiler must reject.
///
/// Results that are used after the database went to another version:
/// ```compile_fail,E0502
/// fn f(database: &mut nmdb::Database) -> nmdb::Result<()> {
///     let all = database.all("Person")?;
///     database.refresh()?;
///     all.len()?;
///     Ok(())
/// }
/// ```
/// An object that is used after it could have been deleted:
/// ```compile_fail,E0502
/// fn f(tx: &mut nmdb::Transaction) -> nmdb::Result<()> {
///     let person = tx.find("Person", 1)?.unwrap();
///     tx.delete_all("Person")?;
///     person.get::<&str>("name")?;
///     Ok(())
/// }
/// ```
/// A text that is used after its property has changed:
/// ```compile_fail,E0502
/// fn f(person: &mut nmdb::ObjectMut) -> nmdb::Result<usize> {
///     let name: &str = person.get("name")?;
///     person.set("name", "Grace")?;
///     Ok(name.len())
/// }
/// ```
/// A text that leaves the transaction:
/// ```compile_fail
/// fn f(database: &mut nmdb::Database) -> nmdb::Result<&str> {
///     database.write(|tx| tx.find("Person", 1)?.unwrap().get("name"))
/// }
/// ```
/// Two objects that can change at the same time:
/// ```compile_fail,E0499
/// fn f(tx: &mut nmdb::Transaction) -> nmdb::Result<()> {
///     let mut a = tx.create("Animal")?;
///     let mut b = tx.create("Animal")?;
///     a.set("name", "Cat")?;
///     b.set("name", "Dog")?;
///     Ok(())
/// }
/// ```
/// A database that changes while something waits for the next version:
/// ```compile_fail,E0502
/// fn f(database: &mut nmdb::Database) -> nmdb::Result<bool> {
///     let changed = database.changed();
///     database.refresh()?;
///     changed.wait(std::time::Duration::MAX)
/// }
/// ```
/// A list in a dictionary that is used after another change to the dictionary:
/// ```compile_fail,E0499
/// fn f(content: &mut nmdb::DictionaryMut) -> nmdb::Result<()> {
///     let mut authors = content.insert_list("authors")?;
///     content.clear()?;
///     authors.push("Ada")
/// }
/// ```
/// A database that goes to another thread:
/// ```compile_fail,E0277
/// fn f<T: Send>() {}
/// f::<nmdb::Database>();
/// ```
/// An object of a frozen database that goes to another thread:
/// ```compile_fail,E0277
/// fn f<T: Send>() {}
/// f::<nmdb::Frozen>();
/// f::<nmdb::Object>();
/// ```
/// A watch that goes to another thread:
/// ```compile_fail,E0277
/// fn f<T: Send>() {}
/// f::<nmdb::Watch<nmdb::Changes>>();
/// ```
/// Results in another thread:
/// ```compile_fail,E0277
/// fn f<T: Sync>() {}
/// f::<nmdb::Results>();
/// ```
#[cfg(doctest)]
struct Rejected;
