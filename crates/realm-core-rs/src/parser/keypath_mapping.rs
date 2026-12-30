//! `realm/parser/keypath_mapping.cpp`: other names for tables and properties in query strings.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::collections::HashMap;

use crate::abi::layout as L;
use crate::db::{p_bytes, Printable};
use crate::table::objects::{get_class_name, get_name};
use crate::table::Table;
use crate::throw::{format, throw_runtime_error};
use crate::types::StringData;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

/// `max_substitutions_allowed`
const MAX_SUBSTITUTIONS: usize = 50;
/// `Group::g_class_name_prefix`, and what fits after it in a table name.
const CLASS_PREFIX: &[u8] = b"class_";
const MAX_CLASS_NAME_LENGTH: usize = 63 - CLASS_PREFIX.len();

/// `KeyPathMapping`
#[derive(Default)]
pub(crate) struct KeyPathMapping {
    /// For the key of each table, what the other names of its properties stand for.
    properties: HashMap<u32, HashMap<Vec<u8>, Vec<u8>>>,
    tables: HashMap<Vec<u8>, Vec<u8>>,
}

/// Adds the name if it is new.
fn add(names: &mut HashMap<Vec<u8>, Vec<u8>>, name: &[u8], native: &[u8]) -> bool {
    let is_new = !names.contains_key(name);
    if is_new {
        names.insert(name.to_vec(), native.to_vec());
    }
    is_new
}

/// A name which can be null.
fn bytes(name: &StringData) -> &[u8] {
    // SAFETY: the name is that of a table in its group, which does not change here.
    unsafe { name.as_bytes() }.unwrap_or_default()
}

/// Follows the names until one stands for itself. Returns that name and whether it is another one. Calls `loops` with
/// the last two names if this does not end.
fn follow(names: Option<&HashMap<Vec<u8>, Vec<u8>>>, name: &[u8], loops: impl Fn(&[u8], &[u8])) -> (Vec<u8>, bool) {
    let mut substitutions = 0;
    let mut name = name;
    while let Some(native) = names.and_then(|names| names.get(name)) {
        if substitutions > MAX_SUBSTITUTIONS {
            loops(name, native); // Throws
        }
        name = native;
        substitutions += 1;
    }
    (name.to_vec(), substitutions > 0)
}

/// `throw MappingError(util::format(fmt, values...))`
fn throw_mapping_error(fmt: &core::ffi::CStr, values: &[Printable]) -> ! {
    throw_runtime_error(&format(fmt, values))
}

impl KeyPathMapping {
    /// `name` in a query for the table then stands for `native`, unless it stands for something else.
    pub(crate) fn add_property(&mut self, table: &Table, name: &[u8], native: &[u8]) -> bool {
        add(self.properties.entry(table.key()).or_default(), name, native)
    }

    pub(crate) fn remove_property(&mut self, table: &Table, name: &[u8]) {
        if let Some(names) = self.properties.get_mut(&table.key()) {
            names.remove(name);
        }
    }

    /// `alias` then stands for the name of the table.
    pub(crate) fn add_table(&mut self, table: &Table, alias: &[u8]) -> bool {
        let name = get_name(table);
        // A name that stands for itself would be a loop.
        alias != bytes(&name) && add(&mut self.tables, alias, bytes(&name))
    }

    /// The name of the table for a name in a query. Throws if the names are a loop.
    pub(crate) fn translate_table_name(&self, identifier: &[u8]) -> Vec<u8> {
        let (name, is_other) = follow(Some(&self.tables), identifier, |_, native| {
            throw_mapping_error(
                c"Substitution loop detected while processing class name mapping from '%1' to '%2'.",
                &[p_bytes(identifier), p_bytes(native)],
            )
        });
        if is_other {
            return name;
        }
        [CLASS_PREFIX, &name[..name.len().min(MAX_CLASS_NAME_LENGTH)]].concat()
    }

    /// The name of the property for a name in a query. Throws if the names are a loop.
    pub(crate) fn translate(&self, table: &Table, identifier: &[u8]) -> Vec<u8> {
        let names = self.properties.get(&table.key());
        let (name, _) = follow(names, identifier, |name, native| {
            throw_mapping_error(
                c"Substitution loop detected while processing '%1' -> '%2' found in type '%3'",
                &[p_bytes(name), p_bytes(native), p_bytes(bytes(&get_class_name(table)))],
            )
        });
        name
    }
}

// --- Strings of the parser ---------------------------------------------------

/// A `std::string` built in place in this buffer (never moved once armed),
/// destroyed when dropped if armed.
pub(super) struct StrGuard {
    buf: [u64; L::StdString_SIZE / 8],
    armed: bool,
}
impl StrGuard {
    pub(super) fn new() -> Self {
        StrGuard { buf: [0; L::StdString_SIZE / 8], armed: false }
    }
    pub(super) fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    pub(super) fn arm(&mut self) {
        self.armed = true;
    }
    /// Destroy now, in place (`drop(x)` would move the string first).
    pub(super) fn destroy(&mut self) {
        if self.armed {
            self.armed = false;
            // SAFETY: armed means the buffer holds a built string.
            unsafe { std_string_dispose(self.p()) }
        }
    }
}
impl Drop for StrGuard {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `std::string(data, size)` from a `string_view` or `StringData`: a null
/// pointer with a nonzero size throws, as libstdc++ does.
///
/// # Safety
///
/// `dst` is storage for a `std::string`; a non-null `data` points to `size`
/// readable bytes.
pub(super) unsafe fn string_from_raw(dst: *mut u8, data: *const u8, size: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if data.is_null() {
            if size != 0 {
                crate::throw::throw_foreign(crate::throw::Class::StdLogicError, b"basic_string: construction from null is not valid");
            }
            std_string_from_bytes(dst, &[]);
        } else {
            std_string_from_bytes(dst, core::slice::from_raw_parts(data, size));
        }
    }
}

/// `std::string(std::string&&)`: the source is left empty and local.
///
/// # Safety
///
/// `dst` is storage for a `std::string` and `src` points to a live one; the
/// two do not overlap.
pub(super) unsafe fn string_move(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let dst_local = dst.add(L::StdString_local_buf);
        let src_local = src.add(L::StdString_local_buf);
        let p = *(src.add(L::StdString_ptr) as *const *mut u8);
        let len = *(src.add(L::StdString_len) as *const usize);
        if p == src_local {
            core::ptr::copy_nonoverlapping(src_local, dst_local, len + 1);
            *(dst.add(L::StdString_ptr) as *mut *mut u8) = dst_local;
        } else {
            *(dst.add(L::StdString_ptr) as *mut *mut u8) = p;
            *(dst.add(L::StdString_heap_capacity) as *mut usize) = *(src.add(L::StdString_heap_capacity) as *const usize);
        }
        *(dst.add(L::StdString_len) as *mut usize) = len;
        *(src.add(L::StdString_ptr) as *mut *mut u8) = src_local;
        *(src.add(L::StdString_len) as *mut usize) = 0;
        *src_local = 0;
    }
}
