//! The public API of the port for Rust: realms, objects, lists and queries without anything unsafe.
//!
//! What reads a realm borrows it, and what changes it needs it alone. So the compiler rules out what other SDKs check when the
//! program runs: an object that is used after a write that could have deleted it, or a text that is not in the file any more.

mod changed;
mod collections;
mod config;
mod error;
mod iter;
mod object;
mod realm;
mod results;
mod value;
mod watch;

pub use changed::Changed;
pub use collections::{Dictionary, DictionaryMut, List, ListMut, Set, SetMut};
pub use config::{Class, Config, Property, Type};
pub use error::{Error, ErrorKind, Result};
pub use iter::Iter;
pub use object::{Object, ObjectMut, ObjectKey};
pub use realm::{Frozen, Migration, Realm, Transaction, View};
pub use results::Results;
pub use value::{Decimal, FromValue, Value};
pub use watch::{Changes, KeyChanges, ObjectChanges, Watch};
