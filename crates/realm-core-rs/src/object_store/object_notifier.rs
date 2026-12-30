//! Port of `object-store/impl/object_notifier.cpp`: finds the changes in one object. In the change set the object has
//! the index 0.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use std::sync::Arc;

use super::change_info::TransactionChangeInfo;
use super::collection_notifier::{NewSource, Notifier, Required, Run, Source, State};
use super::object_changeset::ObjectChangeSet;
use super::results_notifier::Delivery;
use super::shared_realm::RealmRef;
use crate::obj::path::get_id;
use crate::obj::Obj;
use crate::table::Table;
use crate::table_ref::const_table_ref_bool;
use crate::to_string::with_built_string;
use crate::transaction::Transaction;
use crate::types::TableRef;

/// `obj.get_id()`: a text with the class and the primary key.
pub(super) fn id_of(obj: &Obj) -> Vec<u8> {
    // SAFETY: this constructs the string.
    unsafe { with_built_string(|id| _ = get_id(id.cast(), obj), <[u8]>::to_vec) } // Throws
}

/// The table, if it was not removed. The ref must be from this transaction.
fn valid_table<'a>(table: &TableRef, _: &'a Transaction) -> Option<&'a Table> {
    // SAFETY: the memory of a table accessor is kept as long as its group.
    unsafe { const_table_ref_bool(table).then(|| Table::from_ref(table)) }
}

/// `ObjectNotifier`
struct ObjectSource {
    /// The table and the key of the object, until it is removed.
    object: Option<(TableRef, i64)>,
}

/// A notifier for an object of a table in `realm`.
pub(crate) fn object_notifier(realm: &RealmRef, obj: &Obj) -> Arc<Notifier> {
    Notifier::new(
        realm,
        |_| NewSource {
            source: Box::new(ObjectSource { object: Some((obj.table_ref(), obj.key)) }),
            delivery: Delivery::nothing(),
        },
        |_| Some(id_of(obj)), // Throws
        c"Creating ObjectNotifier for %1",
    )
}

impl Source for ObjectSource {
    fn reattach(&mut self, transaction: &Transaction) {
        if let Some((table, _)) = &mut self.object {
            // SAFETY: as in `valid_table`. The old transaction is still there.
            let key = unsafe { Table::from_ref(table) }.key(); // Throws
            *table = transaction.group().table_ref(key); // Throws
        }
    }

    fn require<'a>(&'a self, transaction: &'a Transaction, info: &mut TransactionChangeInfo, _: State) -> Required<'a> {
        let Some(table) = self.object.as_ref().and_then(|(table, _)| valid_table(table, transaction)) else {
            return Required::default();
        };
        info.add_table(table.key());
        Required { slot: None, root_table: Some(table), needs_objects: true }
    }

    fn run(&mut self, transaction: &Transaction, run: Run<'_>) {
        let Some((table, key)) = self.object else { return };
        let (Some(table), Some(info)) = (valid_table(&table, transaction), run.objects.info) else { return };
        let _logger = run.log_duration(c"ObjectNotifier");
        let changes = run.changes;

        let object_changes = info.table(table.key());
        if object_changes.is_some_and(|changes| changes.is_deleted(key)) {
            // The object was deleted in this set of changes, so report it. There can be no more changes.
            changes.deletions.add(0);
            self.object = None;
            return;
        }

        let mut add_columns = |columns: &mut dyn Iterator<Item = i64>| {
            changes.modifications.add(0);
            columns.for_each(|col| changes.columns.entry(col).or_default().add(0));
        };
        let (any_filtered, all_filtered) = run.objects.are_callbacks_filtered();
        if any_filtered {
            // If any callback has a key path filter we check which columns lead to a changed object.
            let columns = run.objects.changed_columns(table, key); // Throws
            if !columns.is_empty() {
                add_columns(&mut columns.into_iter());
            }
            // If all callbacks have filters, the check above covers all of the needed changes.
            if all_filtered {
                return;
            }
        }
        // Finally we add all changes to `changes` which is later used to notify about changed columns.
        if let Some(columns) = object_changes.and_then(|changes: &ObjectChangeSet| changes.modified_columns(key)) {
            add_columns(&mut columns.iter().copied());
        }
    }
}
