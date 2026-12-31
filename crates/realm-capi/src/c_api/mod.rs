//! Ports of `upstream/src/realm/object-store/c_api/`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub mod config;
pub mod conversion;
pub mod error;
pub mod logging;
pub mod scheduler;
pub mod collection;
pub mod set;
pub mod list;
mod shared_ptr;
mod vtable;
mod handle;
pub mod handles;
pub mod dictionary;
pub mod object;
pub mod notifications;
pub mod query;
pub mod realm;
pub mod schema;
mod user_code;
pub mod util;

use crate::c_api::error::set_last_error;
use crate::error::attempt;

/// `wrap_err(f)` from `c_api/util.hpp`:
/// `try { return f(); } catch (...) { set_last_exception(std::current_exception()); return {}; }`.
/// `R::default()` stands for the value-initialised `{}`.
pub(crate) fn wrap_err<R: Default>(f: impl FnOnce() -> R) -> R {
    attempt(f).unwrap_or_else(|error| {
        set_last_error(&error);
        R::default()
    })
}
