//! `realm/parser/`: the query parser.
//!
//! [`grammar`] makes a tree ([`syntax`]) of the query string with the tokens of [`lexer`], and [`driver`] makes a `Query`
//! of the tree.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod bison_tables;
#[cfg(not(test))]
pub(crate) mod driver;
mod flex_tables;
#[cfg_attr(test, allow(dead_code))]
mod grammar;
#[cfg(not(test))]
pub(crate) mod keypath_mapping;
mod lexer;
#[cfg(not(test))]
pub(crate) mod qe;
#[cfg_attr(test, allow(dead_code))]
mod syntax;
