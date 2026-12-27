//! `Table::migrate_sets_and_dictionaries` and `Table::migrate_set_orderings`, which upgrade files
//! of old versions.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::cluster_tree::handle::Step;
use crate::cxx::CxxObj;
use crate::dictionary::d1 as dictionary_d1;
use crate::dictionary::links::migrate as migrate_dictionary;
use crate::libstdcxx::LocalVec;
use crate::link_translator::{cbi_set_d2, cbi_set_set_owner, set_init_at};
use crate::obj::collections::get_dictionary;
use crate::obj::Obj;
use crate::set::{binary_migration_resort, mixed_migrate, mixed_migration_resort, string_migration_resort};

/// The largest `Set<T>`.
const SET_SIZE: usize = 0xc0;

extern "C" {
    #[link_name = "_ZTVN5realm3SetINS_5MixedEEE"]
    static SET_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_10StringDataEEE"]
    static SET_STRING_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_10BinaryDataEEE"]
    static SET_BINARY_VTABLE: [*const u8; 0];
}

/// What a `Set<T>` holds.
#[derive(Clone, Copy)]
enum SetOf {
    Mixed,
    String,
    Binary,
}

/// `auto set = obj.get_set<T>(col_key); migrate(set);`
///
/// # Safety
/// The column must have sets of this type, and `migrate` take one.
unsafe fn with_set(obj: &Obj, col_key: i64, of: SetOf, migrate: unsafe extern "C-unwind" fn(*mut u8)) {
    let vtable = match of {
        SetOf::Mixed => &raw const SET_MIXED_VTABLE,
        SetOf::String => &raw const SET_STRING_VTABLE,
        SetOf::Binary => &raw const SET_BINARY_VTABLE,
    };
    let mut set = CxxObj::<{ SET_SIZE / 8 }>::new();
    // SAFETY: same contract. The set stays in place. Its destructor is that of its base class,
    // which sets the vtable pointers that it needs.
    unsafe {
        set_init_at(set.ptr(), vtable, col_key);
        set.constructed(|set| cbi_set_d2(set));
        cbi_set_set_owner(set.ptr(), (&raw const *obj).cast(), col_key); // Throws
        migrate(set.ptr()); // Throws
    }
}

/// `obj.get_dictionary(col_key).migrate()`
///
/// # Safety
/// The column must have dictionaries.
unsafe fn with_dictionary(obj: &Obj, col_key: i64) {
    let mut dictionary = CxxObj::<{ L::Dictionary_SIZE / 8 }>::new();
    // SAFETY: same contract. The dictionary stays in place.
    unsafe {
        get_dictionary(dictionary.ptr(), obj, col_key); // Throws
        dictionary.constructed(|dictionary| dictionary_d1(dictionary));
        migrate_dictionary(dictionary.ptr()); // Throws
    }
}

/// Runs `migrate` with each object and each of the columns that `is_old` picks.
fn migrate_columns(t: &Table, is_old: impl Fn(i64) -> bool, migrate: impl Fn(&Obj, i64)) {
    let mut col_keys = LocalVec::new();
    for col_key in (0..t.public_column_count()).map(|spec_ndx| t.spec_ndx2colkey(spec_ndx)) {
        if is_old(col_key) {
            col_keys.push(col_key); // Throws
        }
    }
    if col_keys.is_empty() {
        return;
    }
    t.clusters.for_each_object(|obj| {
        for col_key in col_keys.iter() {
            migrate(obj, *col_key); // Throws
        }
        Step::Next
    }); // Throws
}

fn is_set(col_key: i64) -> bool {
    col_attrs(col_key) & ATTR_SET != 0
}

/// `void Table::migrate_sets_and_dictionaries()`
#[export_name = "_ZN5realm5Table29migrate_sets_and_dictionariesEv"]
pub extern "C-unwind" fn migrate_sets_and_dictionaries(t: &Table) {
    let is_old = |col_key| {
        col_attrs(col_key) & ATTR_DICTIONARY != 0 || is_set(col_key) && col_type(col_key) == COL_TYPE_MIXED
    };
    // SAFETY: the columns have dictionaries, or sets of `Mixed`.
    migrate_columns(t, is_old, |obj, col_key| unsafe {
        if is_set(col_key) {
            with_set(obj, col_key, SetOf::Mixed, mixed_migrate); // Throws
        } else {
            with_dictionary(obj, col_key); // Throws
        }
    });
}

/// `void Table::migrate_set_orderings()`
#[export_name = "_ZN5realm5Table21migrate_set_orderingsEv"]
pub extern "C-unwind" fn migrate_set_orderings(t: &Table) {
    let is_old =
        |col_key| is_set(col_key) && matches!(col_type(col_key), COL_TYPE_MIXED | COL_TYPE_STRING | COL_TYPE_BINARY);
    // SAFETY: the sets are of the type of the column.
    migrate_columns(t, is_old, |obj, col_key| unsafe {
        match col_type(col_key) {
            COL_TYPE_MIXED => with_set(obj, col_key, SetOf::Mixed, mixed_migration_resort), // Throws
            COL_TYPE_BINARY => with_set(obj, col_key, SetOf::Binary, binary_migration_resort), // Throws
            _ => with_set(obj, col_key, SetOf::String, string_migration_resort),            // Throws
        }
    });
}
