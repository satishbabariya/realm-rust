//! The public API of the port for Rust: realms, objects, lists and queries without anything unsafe.
//!
//! What reads a realm borrows it, and what changes it needs it alone. So the compiler rules out what other SDKs check when the
//! program runs: an object that is used after a write that could have deleted it, or a text that is not in the file any more.

mod config;
mod error;
mod iter;
mod list;
mod object;
mod realm;
mod results;
mod value;

pub use config::{Class, Config, Property, Type};
pub use error::{Error, Result};
pub use iter::Iter;
pub use list::{List, ListMut};
pub use object::{Object, ObjectMut, ObjectKey};
pub use realm::{Realm, Transaction, View};
pub use results::Results;
pub use value::{FromValue, Value};
