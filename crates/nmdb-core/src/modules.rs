// The modules of the engine. `lib.rs` includes this file, and so does the crate `realm-capi`: it compiles the engine once more
// as a part of itself, so that the C API can use what is private here.

// What a program in Rust has to link. The hybrid has it from CMake.
#[cfg_attr(target_vendor = "apple", link(name = "c++"))]
#[cfg_attr(not(target_vendor = "apple"), link(name = "stdc++"), link(name = "crypto"))]
unsafe extern "C" {}

#[cfg(not(test))]
mod cxx;
#[cfg(not(test))]
pub(crate) mod unique_function;
pub(crate) mod callback_registry;
pub(crate) mod shared_cell;
pub(crate) mod format;
pub(crate) mod log_category;
pub(crate) mod tokenizer;
#[cfg_attr(test, allow(dead_code))] // The tests use only a part.
mod decimal_arithmetic;
#[cfg_attr(test, allow(dead_code, unused_imports))] // The tests use only a part.
mod s2;
pub(crate) mod fixed_blocks;
pub(crate) mod std_sort;
mod col_key;
pub(crate) mod short_string;
pub(crate) mod log_ints;
pub(crate) mod unsigned_ints;
mod ostream;
mod printable;
#[cfg(not(test))]
pub(crate) mod types;
#[cfg(not(test))]
pub(crate) mod libstdcxx;
pub(crate) mod string_data;
mod vec_cell;
pub(crate) mod base64;
#[cfg(not(test))]
pub(crate) mod unicode;
#[cfg(not(test))]
pub(crate) mod output_stream;
#[cfg(not(test))]
pub(crate) mod object_id;
#[cfg(not(test))]
pub(crate) mod uuid;
#[cfg(not(test))]
pub(crate) mod query_value;
#[cfg(not(test))]
pub(crate) mod transact_log;
#[cfg(not(test))]
pub(crate) mod to_string;
#[cfg(not(test))]
pub(crate) mod file_mapper;
#[cfg(not(test))]
pub(crate) mod encrypted_file_mapping;
#[cfg(not(test))]
pub(crate) mod group_writer;
#[cfg(not(test))]
pub(crate) mod alloc_slab;
#[cfg(not(test))]
pub(crate) mod group;
#[cfg(not(test))]
pub(crate) mod cluster_tree;
#[cfg(not(test))]
pub(crate) mod db;
#[cfg(not(test))]
pub(crate) mod transaction;
#[cfg(not(test))]
pub(crate) mod index_string;
#[cfg(not(test))]
pub(crate) mod link_translator;
#[cfg(not(test))]
pub(crate) mod object_converter;
#[cfg(not(test))]
pub(crate) mod geospatial;
#[cfg(not(test))]
pub(crate) mod cluster;
#[cfg(not(test))]
pub(crate) mod dictionary;
#[cfg(not(test))]
#[cfg(not(test))]
pub(crate) mod leaf;
pub(crate) mod needles;
#[cfg(not(test))]
pub(crate) mod expr;
#[cfg(not(test))]
pub(crate) mod query;
#[cfg(not(test))]
pub(crate) mod to_json;
#[cfg(not(test))]
pub(crate) mod obj;
#[cfg(not(test))]
pub(crate) mod collection_parent;
#[cfg(not(test))]
pub(crate) mod btree;
#[cfg(not(test))]
pub(crate) mod thread;
#[cfg(not(test))]
pub(crate) mod interprocess_condvar;
#[cfg(not(test))]
pub(crate) mod decimal128;
#[cfg(not(test))]
pub(crate) mod mixed;
#[cfg(not(test))]
pub(crate) mod history;
#[cfg(not(test))]
pub(crate) mod backup_restore;
#[cfg(not(test))]
pub(crate) mod time;
#[cfg(not(test))]
pub(crate) mod fifo_helper;
#[cfg(not(test))]
pub(crate) mod status;
#[cfg(not(test))]
pub(crate) mod terminate;
#[cfg(not(test))]
pub(crate) mod backtrace;
#[cfg(not(test))]
pub(crate) mod sha_crypto;
#[cfg(not(test))]
pub(crate) mod column_binary;
#[cfg(not(test))]
pub(crate) mod global_key;
mod error;
pub(crate) mod error_codes;
#[cfg(not(test))]
mod throw;
#[cfg(not(test))]
pub(crate) mod replication;
#[cfg(not(test))]
pub(crate) mod serializer;
#[cfg(not(test))]
pub(crate) mod copy_replication;
#[cfg(not(test))]
pub(crate) mod logger;

// The unit tests do not have these. The comparison with C++ is what checks them.
#[cfg(not(test))]
pub(crate) mod abi;
#[cfg(not(test))]
pub(crate) mod array_unsigned;
#[cfg(not(test))]
pub(crate) mod node;
#[cfg(not(test))]
pub(crate) mod spec;
#[cfg(not(test))]
pub(crate) mod alloc;
#[cfg(not(test))]
pub(crate) mod table_ref;
#[cfg(not(test))]
pub(crate) mod obj_list;
#[cfg(not(test))]
pub(crate) mod array;
#[cfg(not(test))]
pub(crate) mod table_view;
#[cfg(not(test))]
pub(crate) mod set;
#[cfg(not(test))]
pub(crate) mod sort_descriptor;
#[cfg(not(test))]
pub(crate) mod collection;
#[cfg(not(test))]
mod json;
#[cfg(not(test))]
mod path_element;
mod rb_tree;
#[cfg(not(test))]
mod shared_ptr;
#[cfg(not(test))]
#[cfg(not(test))]
pub(crate) mod file;
#[cfg(not(test))]
mod file_stream;
#[cfg(not(test))]
mod mutex;
#[cfg(not(test))]
mod race_detector;
#[cfg(not(test))]
mod top_ref_map;

#[cfg(not(test))]
pub(crate) mod table;
#[cfg(not(test))]
pub(crate) mod lst;
#[cfg(not(test))]
pub(crate) mod object_store;
/// The files of `object_store` that call no C++, for their unit tests.
#[cfg(test)]
mod object_store {
    mod collection_change_builder;
    mod index_set;
    mod object_schema;
    mod schema;
    mod scheduler;
}
pub(crate) mod parser;
#[cfg(not(test))]
pub mod api;
