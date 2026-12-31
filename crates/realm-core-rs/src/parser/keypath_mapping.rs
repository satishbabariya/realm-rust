//! `realm/parser/keypath_mapping.cpp`: other names for tables and properties in query strings.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::collections::HashMap;

use crate::db::{p_bytes, Printable};
use crate::error::Error;
use crate::table::objects::{get_class_name, get_name};
use crate::table::Table;
use crate::throw::{format, Class};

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

/// Follows the names until one stands for itself. Returns that name and whether it is another one. Fails with what
/// `loops` makes of the last two names if this does not end.
fn follow(
    names: Option<&HashMap<Vec<u8>, Vec<u8>>>,
    name: &[u8],
    loops: impl Fn(&[u8], &[u8]) -> Error,
) -> Result<(Vec<u8>, bool), Error> {
    let mut substitutions = 0;
    let mut name = name;
    while let Some(native) = names.and_then(|names| names.get(name)) {
        if substitutions > MAX_SUBSTITUTIONS {
            return Err(loops(name, native));
        }
        name = native;
        substitutions += 1;
    }
    Ok((name.to_vec(), substitutions > 0))
}

/// `MappingError(util::format(fmt, values...))`
fn mapping_error(fmt: &core::ffi::CStr, values: &[Printable]) -> Error {
    Error::foreign(Class::StdRuntimeError, format(fmt, values))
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
        alias != name && add(&mut self.tables, alias, name)
    }

    /// The name of the table for a name in a query. An error if the names are a loop.
    pub(crate) fn translate_table_name(&self, identifier: &[u8]) -> Result<Vec<u8>, Error> {
        let (name, is_other) = follow(Some(&self.tables), identifier, |_, native| {
            mapping_error(
                c"Substitution loop detected while processing class name mapping from '%1' to '%2'.",
                &[p_bytes(identifier), p_bytes(native)],
            )
        })?;
        if is_other {
            return Ok(name);
        }
        Ok([CLASS_PREFIX, &name[..name.len().min(MAX_CLASS_NAME_LENGTH)]].concat())
    }

    /// The name of the property for a name in a query. An error if the names are a loop.
    pub(crate) fn translate(&self, table: &Table, identifier: &[u8]) -> Result<Vec<u8>, Error> {
        let names = self.properties.get(&table.key());
        let (name, _) = follow(names, identifier, |name, native| {
            mapping_error(
                c"Substitution loop detected while processing '%1' -> '%2' found in type '%3'",
                &[p_bytes(name), p_bytes(native), p_bytes(get_class_name(table))],
            )
        })?;
        Ok(name)
    }
}
