//! Port of `object-store/impl/list_notifier.cpp`: finds the changes in a list, set or dictionary.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ops::Deref;
use std::sync::Arc;

use super::change_info::TransactionChangeInfo;
use super::collection_change_builder::CollectionChangeBuilder;
use super::collection_notifier::{NewSource, Notifier, Required, Run, Source, State};
use super::object_notifier::id_of;
use super::results_notifier::Delivery;
use super::shared_realm::RealmRef;
use crate::collection::base::CollectionBase;
use crate::obj::Obj;
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::to_string::with_ostringstream_str;
use crate::transaction::import::import_copy_of_collection;
use crate::transaction::Transaction;

/// A `std::shared_ptr<CollectionBase>` that is not null.
#[derive(Clone)]
pub(super) struct CollectionRef(SharedPtr);

impl CollectionRef {
    /// `None` for null.
    ///
    /// # Safety
    /// `collection` must be null or have a collection, whose transaction is not closed before the pointer is dropped.
    pub(super) unsafe fn new(collection: SharedPtr) -> Option<Self> {
        (!collection.get().is_null()).then_some(CollectionRef(collection))
    }

    /// `transaction.import_copy_of(*this)`
    pub(super) fn import(&self, transaction: &Transaction) -> Option<Self> {
        let mut copy = SharedPtr::null();
        // SAFETY: this has a collection, and so does the copy, if there is one.
        unsafe {
            import_copy_of_collection(&mut copy, transaction.as_ptr(), self.as_ptr()); // Throws
            Self::new(copy)
        }
    }
}

impl Deref for CollectionRef {
    type Target = CollectionBase;
    fn deref(&self) -> &CollectionBase {
        // SAFETY: this has a collection.
        unsafe { CollectionBase::from_ptr(self.0.get()) }
    }
}

impl CollectionBase {
    /// A text with the kind of the collection, its object, and where it is there. Something else can follow.
    pub(super) fn describe(&self, suffix: &str) -> Vec<u8> {
        let mut path = self.short_path(); // Throws
        // SAFETY: the name is in the file until that changes.
        path.set_first_key(unsafe { self.property_name().as_bytes() }.unwrap_or_default()); // Throws
        with_ostringstream_str(
            |out| {
                out.write(self.collection_type().name()).put(b' ').write(&id_of(&self.obj())); // Throws
                path.write_to(out); // Throws
                out.write(suffix.as_bytes()); // Throws
            },
            |text| text.as_bytes().to_vec(),
        ) // Throws
    }

    /// The changes in this collection are added to `info`. The result is that of `add_collection`.
    pub(super) fn observe(&self, info: &mut TransactionChangeInfo) -> usize {
        info.add_collection(self.table().key(), self.owner_key(), self.stable_path().to_vec()) // Throws
    }

    /// Modifications to nested values in a mixed value are recorded with the number of its `StableIndex`, so we have to
    /// look up the actual index afterwards.
    pub(super) fn add_nested_modifications(&self, changes: &mut CollectionChangeBuilder) {
        let CollectionChangeBuilder { paths, modifications, .. } = changes;
        paths.iter().filter_map(|salt| self.find_salt(*salt)).for_each(|index| modifications.add(index)); // Throws
    }
}

/// `ListNotifier`
struct ListSource {
    /// `None` if it was deleted.
    list: Option<CollectionRef>,
    /// The last known size of the collection. Used to report that all elements were deleted with the collection.
    prev_size: usize,
    /// Whether the elements are links to objects.
    has_objects: bool,
}

/// The same collection in another transaction, if its object is there.
fn find_in(transaction: &Transaction, list: &CollectionBase) -> Option<CollectionRef> {
    let obj: Obj = transaction.group().table(list.table().key()).clusters.find(list.owner_key())?; // Throws
    let path: Vec<u64> = list.stable_path().iter().map(|index| index.to_bits()).collect(); // Throws
    // SAFETY: the pointer has a collection of this transaction, or null.
    unsafe { CollectionRef::new(obj.collection_by_stable_path(&path)) } // Throws
}

/// A notifier for a collection of an object in `realm`. `has_objects` says if its elements are links to objects.
pub(crate) fn list_notifier(realm: &RealmRef, list: &CollectionBase, has_objects: bool) -> Arc<Notifier> {
    Notifier::new(
        realm,
        |transaction| {
            let source = ListSource { prev_size: list.len(), list: find_in(transaction, list), has_objects }; // Throws
            NewSource { source: Box::new(source), delivery: Delivery::nothing() }
        },
        |logger| logger.is_debugging().then(|| list.describe("")), // Throws
        c"Creating CollectionNotifier for %1",
    )
}

impl ListSource {
    fn attached_list(&self) -> Option<&CollectionRef> {
        self.list.as_ref().filter(|list| list.is_attached()) // Throws
    }
}

impl Source for ListSource {
    fn reattach(&mut self, transaction: &Transaction) {
        self.list = self.list.as_ref().and_then(|list| find_in(transaction, list)); // Throws
    }

    fn require<'a>(&'a self, _: &'a Transaction, info: &mut TransactionChangeInfo, _: State) -> Required<'a> {
        // The origin object may have been deleted after the notification was added.
        let Some(list) = self.attached_list() else { return Required::default() };
        let slot = Some(list.observe(info)); // Throws
        Required { slot, root_table: self.has_objects.then(|| list.table()), needs_objects: true }
    }

    fn run(&mut self, _: &Transaction, mut run: Run<'_>) {
        let _logger = run.log_duration(c"ListNotifier");
        let Some(list) = self.list.as_ref().filter(|list| list.is_attached()) else {
            // The list was deleted, so report all of the rows being removed if this is the first run after that.
            match core::mem::take(&mut self.prev_size) {
                0 => *run.changes = CollectionChangeBuilder::default(),
                prev_size => run.changes.deletions.set(prev_size),
            }
            run.report_deletion();
            return;
        };
        self.prev_size = list.len(); // Throws

        if run.objects.info.is_some() && self.has_objects {
            let target = list.obj().target_table(list.col_key()); // Throws
            // SAFETY: the table is in the transaction of the list.
            let target = unsafe { Table::from_ref(&target) };
            let mut objects = run.objects.checker(target); // Throws
            let changes = &mut *run.changes;
            let mut is_changed = |index| {
                let link = list.get_any(index); // Throws
                !link.is_null() && objects.is_changed(link.int_val()) // Throws
            };
            for index in 0..self.prev_size {
                if !changes.modifications.contains(index) && is_changed(index) {
                    changes.modifications.add(index);
                }
            }
            for index in changes.moves.iter().map(|m| m.to) {
                if !changes.modifications.contains(index) && is_changed(index) {
                    changes.modifications.add(index);
                }
            }
        }
        list.add_nested_modifications(run.changes); // Throws
    }
}
