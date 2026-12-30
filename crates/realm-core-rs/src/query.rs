//! `query.cpp`: `Query` and the node templates it instantiates.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod cond;
pub(crate) mod leaf;
pub(crate) mod state;
pub(crate) mod nodes;
pub(crate) mod q;
pub(crate) mod q_build;
pub(crate) mod query_box;
core::arch::global_asm!(include_str!("query/rtti.s"), options(att_syntax));
pub(crate) mod q_exec;
