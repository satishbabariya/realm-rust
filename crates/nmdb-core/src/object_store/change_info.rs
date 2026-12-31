//! `TransactionChangeInfo` of `object-store/impl/collection_notifier.hpp`, and the observer of
//! `object-store/impl/transact_log_handler.cpp` that fills it from a transaction log.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::collection_change_builder::CollectionChangeBuilder;
use super::object_changeset::ObjectChangeSet;
use super::unsupported_schema_change::unsupported_schema_change;
use crate::error::Error;
use crate::obj::TABLE_KEY_NULL;
use crate::transact_log::parser::InstructionHandler;
use crate::transact_log::StableIndex;

/// `CollectionChangeInfo`: a collection whose changes are needed.
struct ObservedCollection {
    table: u32,
    obj: i64,
    path: Vec<StableIndex>,
    /// Where its changes are in `changes`.
    slot: usize,
}

impl ObservedCollection {
    fn is_same_as(&self, other: &Self) -> bool {
        self.table == other.table && self.path == other.path && self.obj == other.obj
    }
}

/// Which changes are needed from a transaction log, and later those changes.
#[derive(Default)]
pub(crate) struct TransactionChangeInfo {
    /// Without those whose object was deleted.
    collections: Vec<ObservedCollection>,
    changes: Vec<CollectionChangeBuilder>,
    /// After the log is read there are only tables with changes.
    tables: HashMap<u32, ObjectChangeSet>,
    pub(crate) schema_changed: bool,
}

impl TransactionChangeInfo {
    /// The result is the number for [`take_changes`](Self::take_changes).
    pub(crate) fn add_collection(&mut self, table: u32, obj: i64, path: Vec<StableIndex>) -> usize {
        let slot = self.changes.len();
        self.changes.push(CollectionChangeBuilder::default());
        self.collections.push(ObservedCollection { table, obj, path, slot });
        slot
    }

    pub(crate) fn add_table(&mut self, table: u32) {
        self.tables.entry(table).or_default();
    }

    /// Whether no changes are needed.
    pub(crate) fn is_empty(&self) -> bool {
        self.tables.is_empty() && self.collections.is_empty()
    }

    pub(crate) fn table(&self, table: u32) -> Option<&ObjectChangeSet> {
        self.tables.get(&table)
    }

    pub(crate) fn take_changes(&mut self, slot: usize) -> CollectionChangeBuilder {
        core::mem::take(&mut self.changes[slot])
    }

    /// If a collection was added more than once, only the first got its changes from the log. This copies them to
    /// the others.
    pub(crate) fn copy_changes_to_duplicates(&mut self) {
        for (i, collection) in self.collections.iter().enumerate().rev() {
            if let Some(first) = self.collections[..i].iter().find(|other| other.is_same_as(collection)) {
                let changes = self.changes[first.slot].clone();
                self.changes[collection.slot].merge(changes);
            }
        }
    }
}

/// `TransactLogObserver`: fills a [`TransactionChangeInfo`].
pub(crate) struct TransactLogObserver<'a> {
    info: &'a mut TransactionChangeInfo,
    current_table: u32,
    /// The changes of the current table, if they are needed. While it is the current one they are not in the map.
    active_table: Option<ObjectChangeSet>,
    /// The slot of the current collection, if its changes are needed.
    active_collection: Option<usize>,
}

impl<'a> TransactLogObserver<'a> {
    pub(crate) fn new(info: &'a mut TransactionChangeInfo) -> Self {
        TransactLogObserver { info, current_table: TABLE_KEY_NULL, active_table: None, active_collection: None }
    }

    fn put_back_table(&mut self) {
        if let Some(changes) = self.active_table.take() {
            self.info.tables.insert(self.current_table, changes);
        }
    }

    fn collection(&mut self) -> Option<&mut CollectionChangeBuilder> {
        self.active_collection.map(|slot| &mut self.info.changes[slot])
    }
}

impl InstructionHandler for TransactLogObserver<'_> {
    fn select_table(&mut self, key: u32) {
        self.put_back_table();
        self.current_table = key;
        self.active_table = self.info.tables.remove(&key);
    }

    fn modify_object(&mut self, col: i64, key: i64) {
        if let Some(changes) = &mut self.active_table {
            changes.object_modified(key, col);
        }
    }

    fn create_object(&mut self, key: i64) {
        if let Some(changes) = &mut self.active_table {
            changes.object_created(key);
        }
    }

    fn remove_object(&mut self, key: i64) {
        let Some(changes) = &mut self.active_table else { return };
        changes.object_removed(key);
        let collections = &mut self.info.collections;
        let mut i = 0;
        while i < collections.len() {
            if collections[i].table == self.current_table && collections[i].obj == key {
                // As in C++, the one that is at this place now is not checked.
                collections.swap_remove(i);
            }
            i += 1;
        }
    }

    fn collection_set(&mut self, ndx: usize) {
        if let Some(changes) = self.collection() {
            changes.modify(ndx);
        }
    }

    fn collection_insert(&mut self, ndx: usize) {
        if let Some(changes) = self.collection() {
            changes.insert(ndx);
        }
    }

    fn collection_move(&mut self, from: usize, to: usize) {
        if let Some(changes) = self.collection() {
            changes.move_element(from, to);
        }
    }

    fn collection_erase(&mut self, ndx: usize) {
        if let Some(changes) = self.collection() {
            changes.erase(ndx);
        }
    }

    fn collection_clear(&mut self, old_size: usize) {
        if let Some(changes) = self.collection() {
            changes.clear(old_size);
        }
    }

    fn select_collection(&mut self, col: i64, key: i64, path: &[StableIndex]) {
        self.modify_object(col, key);
        self.active_collection = None;
        let TransactionChangeInfo { collections, changes, .. } = &mut *self.info;
        for c in collections.iter().filter(|c| c.table == self.current_table && c.obj == key) {
            match path.strip_prefix(&c.path[..]) {
                None => {}
                // If there is more than one, the changes are copied to the others later.
                Some([]) => self.active_collection = self.active_collection.or(Some(c.slot)),
                Some([element, ..]) => {
                    changes[c.slot].paths.insert(element.salt());
                }
            }
        }
    }

    fn insert_column(&mut self) {
        self.info.schema_changed = true;
    }

    fn insert_group_level_table(&mut self) {
        self.info.schema_changed = true;
    }

    fn typed_link_change(&mut self) {
        self.info.schema_changed = true;
    }

    fn incompatible_schema_change(&mut self) -> Result<(), Error> {
        Err(unsupported_schema_change())
    }

    fn parse_complete(&mut self) -> Result<(), Error> {
        self.put_back_table();
        let TransactionChangeInfo { collections, changes, tables, .. } = &mut *self.info;
        for collection in collections.iter() {
            changes[collection.slot].clean_up_stale_moves();
        }
        tables.retain(|_, changes| !changes.is_empty());
        Ok(())
    }
}
