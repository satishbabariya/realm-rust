//! Rust replacements for realm-core translation units.
//!
//! Every item here is linked into the *hybrid* stack only. The oracle keeps using
//! the original C++, and `make diff-test` compares the `.realm` files the two stacks
//! produce. Byte-identity is the acceptance criterion — see CLAUDE.md.
//!
//! When adding a unit:
//!   - export the exact Itanium-mangled C++ symbol with `#[export_name = "..."]`
//!     (read it off `nm build/oracle/realm-core/src/realm/librealm.a`)
//!   - every symbol the C++ object defines must be defined here, or ld will extract
//!     the C++ object for the missing one and the replacement is partial
//!   - `#[repr(C)]` on anything crossing the boundary or reaching the file
//!   - mirror the C++ width/alignment arithmetic rather than re-deriving it
//!     (see .claude/rules/format-fidelity.md)
//!   - add the unit's path to `ported_units.txt`; `make hybrid` checks the link map

#![deny(improper_ctypes_definitions)]
// The rules for unsafe code (.claude/rules/unsafe-rust.md) hold for every module.
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

#[cfg(not(test))]
mod panic_abort;
#[cfg(not(test))]
mod cxx;
#[cfg(not(test))]
pub(crate) mod basic_array;
#[cfg(not(test))]
pub(crate) mod catch;
#[cfg(not(test))]
pub(crate) mod unique_function;
pub(crate) mod callback_registry;
pub(crate) mod shared_cell;
pub(crate) mod abi_narrow;
pub(crate) mod disable_sync_to_disk;
pub(crate) mod format;
pub(crate) mod fixed_blocks;
pub(crate) mod std_sort;
mod col_key;
pub(crate) mod short_string;
pub(crate) mod log_ints;
pub(crate) mod unsigned_ints;
mod printable;
pub(crate) mod types;
#[cfg(not(test))]
pub(crate) mod libstdcxx;
pub(crate) mod string_data;
pub(crate) mod utilities;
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
pub(crate) mod query_engine;
#[cfg(not(test))]
pub(crate) mod query_expression;
#[cfg(not(test))]
pub(crate) mod query;
#[cfg(not(test))]
pub(crate) mod to_json;
#[cfg(not(test))]
pub(crate) mod obj;
#[cfg(not(test))]
pub(crate) mod collection_parent;
#[cfg(not(test))]
pub(crate) mod bpt;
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
pub(crate) mod demangle;
#[cfg(not(test))]
pub(crate) mod basic_system_errors;
#[cfg(not(test))]
pub(crate) mod memory_stream;
#[cfg(not(test))]
pub(crate) mod fifo_helper;
#[cfg(not(test))]
pub(crate) mod status;
#[cfg(not(test))]
pub(crate) mod terminate;
#[cfg(not(test))]
pub(crate) mod backtrace;
#[cfg(not(test))]
pub(crate) mod util_exception;
#[cfg(not(test))]
pub(crate) mod sha_crypto;
#[cfg(not(test))]
pub(crate) mod column_binary;
#[cfg(not(test))]
pub(crate) mod global_key;
#[cfg(not(test))]
pub(crate) mod tokenizer;
#[cfg(not(test))]
pub(crate) mod exceptions;
#[cfg(not(test))]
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

// Units that call into, or are called through, C++ objects. They reference C++
// symbols that only exist when linked into the hybrid, so they are left out of
// the `cargo test` binary, which has no C++ to link against. Their evidence is
// `make diff-test`, not unit tests.
#[cfg(not(test))]
pub(crate) mod abi;
#[cfg(not(test))]
pub(crate) mod array_decimal128;
#[cfg(not(test))]
pub(crate) mod array_blob;
#[cfg(not(test))]
pub(crate) mod array_blobs_small;
#[cfg(not(test))]
pub(crate) mod array_timestamp;
#[cfg(not(test))]
pub(crate) mod array_key;
#[cfg(not(test))]
pub(crate) mod array_unsigned;
#[cfg(not(test))]
pub(crate) mod array_fixed_bytes;
#[cfg(not(test))]
pub(crate) mod array_mixed;
#[cfg(not(test))]
pub(crate) mod array_blobs_big;
#[cfg(not(test))]
pub(crate) mod array_binary;
#[cfg(not(test))]
pub(crate) mod array_string_short;
#[cfg(not(test))]
pub(crate) mod array_string;
#[cfg(not(test))]
pub(crate) mod array_integer;
#[cfg(not(test))]
pub(crate) mod array_backlink;
#[cfg(not(test))]
pub(crate) mod int_tree;
#[cfg(not(test))]
pub(crate) mod bplustree;
#[cfg(not(test))]
pub(crate) mod node;
#[cfg(not(test))]
pub(crate) mod spec;
pub(crate) mod array_with_find;
#[cfg(not(test))]
pub(crate) mod alloc;
#[cfg(not(test))]
mod header_inline;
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
pub(crate) mod version;
#[cfg(not(test))]
pub(crate) mod misc_ext_errors;
#[cfg(not(test))]
pub(crate) mod char_buffer;
#[cfg(not(test))]
pub(crate) mod error_category;
#[cfg(not(test))]
pub(crate) mod misc_errors;
#[cfg(not(test))]
pub(crate) mod random;
#[cfg(not(test))]
pub(crate) mod resource_limits;
#[cfg(not(test))]
pub(crate) mod cli_args;
#[cfg(not(test))]
pub(crate) mod platform_info;
#[cfg(not(test))]
pub(crate) mod enum_mapper;
#[cfg(not(test))]
pub(crate) mod json_parser;
#[cfg(not(test))]
pub(crate) mod bson_regex;
#[cfg(not(test))]
pub(crate) mod bson;
#[cfg(not(test))]
pub(crate) mod simulated_failure;
#[cfg(not(test))]
pub(crate) mod memory_output_stream;
#[cfg(not(test))]
mod mixed_value;
#[cfg(not(test))]
mod path_element;
#[cfg(not(test))]
mod rb_tree;
#[cfg(not(test))]
mod shared_ptr;
#[cfg(not(test))]
pub(crate) mod timestamp_formatter;
#[cfg(not(test))]
pub(crate) mod uri;
#[cfg(not(test))]
pub(crate) mod load_file;
#[cfg(not(test))]
pub(crate) mod timestamp_logger;
#[cfg(not(test))]
pub(crate) mod chunked_binary;
#[cfg(not(test))]
pub(crate) mod compression;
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
mod deque;

/// Entries in `ported_units.txt`, counted at compile time so the probe cannot drift.
const PORTED_UNITS: u32 = {
    let src = include_str!("../ported_units.txt").as_bytes();
    let mut i = 0;
    let mut n = 0u32;
    let mut line_start = true;
    let mut counted = false;
    while i < src.len() {
        let c = src[i];
        if c == b'\n' {
            line_start = true;
            counted = false;
        } else if line_start && (c == b' ' || c == b'\t') {
            // leading whitespace: still at line start
        } else if line_start && c == b'#' {
            line_start = false;
            counted = true; // comment line, never counts
        } else if !counted {
            n += 1;
            counted = true;
            line_start = false;
        } else {
            line_start = false;
        }
        i += 1;
    }
    n
};

/// Presence probe for the hybrid build, and the number of units it serves.
///
/// trace_runner references this under HARNESS_HYBRID, which is what makes ld
/// extract the crate's object (and with it every ported definition) before it
/// reaches librealm.a.
#[no_mangle]
pub extern "C" fn realm_rs_units_ported() -> u32 {
    PORTED_UNITS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_counts_manifest_entries() {
        let n = include_str!("../ported_units.txt")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .count() as u32;
        assert_eq!(realm_rs_units_ported(), n);
    }
}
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
#[cfg(not(test))]
pub(crate) mod parser;
#[cfg(not(test))]
pub(crate) mod c_api;
