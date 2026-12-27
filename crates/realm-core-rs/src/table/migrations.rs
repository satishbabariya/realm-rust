//! `Table::migrate_sets_and_dictionaries` and `Table::migrate_set_orderings`, which upgrade files
//! of old versions.

#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::cluster_tree::handle::Step;
use crate::collection_parent::elem::{BinE, MixE, StrE};
use crate::collection_parent::set_t::Set;
use crate::dictionary::Dictionary;
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::set::resort_all;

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
    migrate_columns(t, is_old, |obj, col_key| {
        if is_set(col_key) {
            Set::<MixE>::with_owner(obj, col_key, Set::<MixE>::migrate); // Throws
        } else {
            // SAFETY: the object is constructed, and the column has dictionaries.
            unsafe { Dictionary::with_updated_owner(obj, col_key, Dictionary::migrate) }; // Throws
        }
    });
}

/// `void Table::migrate_set_orderings()`
#[export_name = "_ZN5realm5Table21migrate_set_orderingsEv"]
pub extern "C-unwind" fn migrate_set_orderings(t: &Table) {
    let is_old =
        |col_key| is_set(col_key) && matches!(col_type(col_key), COL_TYPE_MIXED | COL_TYPE_STRING | COL_TYPE_BINARY);
    migrate_columns(t, is_old, |obj, col_key| {
        // Throws
        match col_type(col_key) {
            COL_TYPE_MIXED => Set::<MixE>::with_owner(obj, col_key, Set::<MixE>::migration_resort),
            COL_TYPE_BINARY => Set::<BinE>::with_owner(obj, col_key, resort_all),
            _ => Set::<StrE>::with_owner(obj, col_key, resort_all),
        }
    });
}
