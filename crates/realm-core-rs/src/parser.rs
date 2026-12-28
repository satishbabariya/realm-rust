//! `realm/parser/`: the query parser.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod bison_tables;
mod flex_tables;
pub mod keypath_mapping;
pub mod query_bison;
pub mod query_flex;
pub(crate) mod qe;
pub(crate) mod driver;
