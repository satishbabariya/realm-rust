//! Port of `object-store/dictionary.cpp`: `object_store::Dictionary`, the
//! object-store accessor for a dictionary property, and
//! `DictionaryChangeSet`, the key-based change set its key-based
//! notification callbacks receive.
//!
//! [`Dictionary`] is an ordinary Rust type, see `collection.rs`. Its methods forward to the core
//! dictionary, which is ported in `crate::dictionary`.
//!
//! The keys of a dictionary are a collection, too: [`Keys`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) use super::collection::Dictionary;
use super::collection_change_builder::CollectionChangeSet;
use super::collection_notifier::{lock, NotificationToken};
use super::deep_change_checker::KeyPathArray;
use super::index_set::IndexSet;
use super::results::core_impl::construct_from_collection;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use std::sync::{Arc, Mutex};

use crate::dictionary::Dictionary as CoreDictionary;
use crate::libstdcxx::StdVec;
use crate::obj::Obj;
use crate::collection::base::{
    Aggregate, CollectionBase, CollectionBaseImpl, CollectionPtr, CollectionType, UpdateStatus,
};
use crate::transaction::import::import_collection;
use crate::db::txn::TransactionRef;
use crate::table::columns::get_parent_group;
use crate::transaction::Transaction;

// ---------------------------------------------------------------------------
// The accessor
// ---------------------------------------------------------------------------

impl Dictionary {
    fn elements(&self) -> &CoreDictionary {
        self.core_as(|core| core.as_dictionary()) // Throws
    }

    /// `find_any(value)`: the index, or `usize::MAX`.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_any(&self, value: Mixed) -> usize {
        // SAFETY: same contract.
        unsafe { self.elements().find_first(value) }.unwrap_or(usize::MAX) // Throws
    }

    /// `insert_embedded(key)`: a new object with this key.
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn insert_embedded(&self, key: StringData) -> Obj {
        // SAFETY: same contract.
        unsafe { self.elements().create_and_insert(key.into()) } // Throws
    }

    /// `insert_any(key, value)`: the index, and whether the key is new.
    ///
    /// # Safety
    /// The key and the data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn insert_any(&self, key: StringData, value: Mixed) -> (usize, bool) {
        // SAFETY: same contract.
        unsafe { self.elements().insert(key.into(), value) } // Throws
    }

    /// `try_erase(key)`: whether it was there.
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn try_erase(&self, key: StringData) -> bool {
        self.verify_in_transaction();
        // SAFETY: same contract.
        unsafe { self.elements().try_erase(key.into()) } // Throws
    }

    pub(crate) fn remove_all(&self) {
        self.verify_in_transaction();
        self.elements().clear() // Throws
    }

    /// `get_object(key)`: the linked object.
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn object(&self, key: StringData) -> Obj {
        // SAFETY: same contract.
        unsafe { self.elements().get_object(&key.into()) } // Throws
    }

    /// `try_get_any(key)`
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn try_get_any(&self, key: StringData) -> Option<Mixed> {
        // SAFETY: same contract.
        unsafe { self.elements().try_get(&key.into()) } // Throws
    }

    /// `get_pair(ndx)`: the key and the value.
    pub(crate) fn pair(&self, ndx: usize) -> (StringData, Mixed) {
        self.verify_attached();
        let (key, value) = self.elements().get_pair(ndx); // Throws
        (key.get_string(), value)
    }

    /// `contains(key)`
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn contains(&self, key: StringData) -> bool {
        // SAFETY: same contract.
        unsafe { self.elements().find_key(&key.into()) }.is_some() // Throws
    }

    /// `get_keys()`: the keys as `Results`.
    ///
    /// # Safety
    /// `results` must be memory for a `Results`.
    pub(crate) unsafe fn keys(&self, results: *mut u8) {
        self.verify_attached();
        self.elements();
        #[allow(clippy::arc_with_non_send_sync)] // One thread at a time uses a collection.
        let keys = Arc::new(Keys(self.core_ptr().clone()));
        // SAFETY: same contract.
        unsafe { construct_from_collection(results, self.realm().shared().clone(), keys) } // Throws
    }
}

// ---------------------------------------------------------------------------
// The keys
// ---------------------------------------------------------------------------

/// `DictionaryKeyAdapter`: the keys of a dictionary as a collection.
struct Keys(CollectionPtr);

impl Keys {
    fn dictionary(&self) -> &CoreDictionary {
        self.0.as_dictionary().expect("the collection is a dictionary")
    }
}

impl CollectionBase for Keys {
    fn state(&self) -> &CollectionBaseImpl {
        self.0.state()
    }

    fn collection_type(&self) -> CollectionType {
        CollectionType::List
    }

    /// The column of the dictionary, but with the type of the keys.
    fn col_key(&self) -> i64 {
        const TYPE_SHIFT: u32 = 16;
        const TYPE_MASK: i64 = 0x3f << TYPE_SHIFT;
        let dictionary = self.dictionary();
        dictionary.base().col_key() & !TYPE_MASK | i64::from(dictionary.key_type()) << TYPE_SHIFT
    }

    fn len(&self) -> usize {
        self.dictionary().len() // Throws
    }

    fn get_any(&self, ndx: usize) -> Mixed {
        self.dictionary().get_key(ndx) // Throws
    }

    unsafe fn find_any(&self, value: Mixed) -> usize {
        // SAFETY: same contract.
        unsafe { self.dictionary().find_key(&value) }.unwrap_or(usize::MAX)
    }

    fn sort(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.dictionary().sort_keys(indices, ascending) // Throws
    }

    /// The keys are distinct already.
    fn distinct(&self, indices: &mut StdVec<usize>, _order: Option<bool>) {
        self.dictionary().align_indices(indices) // Throws
    }

    /// C++ stops the process here.
    fn aggregate(&self, _kind: Aggregate) -> Option<Mixed> {
        None
    }

    fn clear(&self) {
        self.dictionary().clear() // Throws
    }

    fn update_if_needed(&self) -> UpdateStatus {
        self.dictionary().update_if_needed() // Throws
    }
}

// ---------------------------------------------------------------------------
// Key-based notifications
// ---------------------------------------------------------------------------

/// The changes in a dictionary, with keys in the place of indices.
///
/// `DictionaryChangeSet`
#[derive(Clone, Default)]
pub(crate) struct DictionaryChangeSet {
    pub(crate) deletions: Vec<Vec<u8>>,
    pub(crate) insertions: Vec<Vec<u8>>,
    pub(crate) modifications: Vec<Vec<u8>>,
    pub(crate) collection_root_was_deleted: bool,
    pub(crate) collection_was_cleared: bool,
}

/// A dictionary of the version for which the callback was called last. It has the keys that are deleted after that.
struct Previous {
    dictionary: Option<CollectionPtr>,
    /// It is dropped after the dictionary, which uses it.
    transaction: TransactionRef,
}

/// What a callback for keys knows of the dictionary.
struct Versions {
    current: CollectionPtr,
    /// It is `None` once the dictionary was deleted.
    previous: Option<Previous>,
}

// SAFETY: the callback is called on the thread of the realm only. It can be dropped on any thread, as in C++: the reference
// counts are atomic, and nothing else has the previous version.
unsafe impl Send for Versions {}

/// The keys at these indices.
fn keys_at(dictionary: Option<&dyn CollectionBase>, indices: &IndexSet) -> Vec<Vec<u8>> {
    let Some(dictionary) = dictionary.and_then(|core| core.as_dictionary()) else { return Vec::new() };
    // SAFETY: the key is in the file, and copied before that can change.
    let key = |ndx| unsafe { dictionary.get_key(ndx).get_string().as_bytes() }.unwrap_or_default().to_vec(); // Throws
    indices.iter().map(key).collect()
}

/// The transaction that the collection belongs to.
fn transaction_of(collection: &dyn CollectionBase) -> &Transaction {
    // SAFETY: the group of an attached collection is a transaction.
    unsafe { Transaction::from_ptr(get_parent_group(collection.table())) } // Throws
}

impl Dictionary {
    /// `add_key_based_notification_callback(callback, key_paths)`
    pub(crate) fn add_key_based_notification_callback(
        &mut self,
        callback: impl Fn(DictionaryChangeSet) + Send + Sync + 'static,
        key_paths: Option<KeyPathArray>,
    ) -> NotificationToken {
        self.elements(); // Throws
        let dictionary = self.core_ptr().clone();
        let transaction = transaction_of(&*dictionary).duplicate(); // Throws
        // SAFETY: the object of an accessor is one of its realm.
        let copy = unsafe { import_collection(transaction.group(), &*dictionary) }; // Throws
        let previous = Previous { dictionary: copy, transaction };
        let versions = Mutex::new(Versions { current: dictionary, previous: Some(previous) });

        let handler = move |c: &CollectionChangeSet| {
            let changes = {
                let Versions { current, previous } = &mut *lock(&versions);
                let changes = DictionaryChangeSet {
                    deletions: keys_at(previous.as_ref().and_then(|previous| previous.dictionary.as_deref()), &c.deletions),
                    insertions: keys_at(Some(&**current), &c.insertions),
                    modifications: keys_at(Some(&**current), &c.modifications_new),
                    collection_root_was_deleted: c.collection_root_was_deleted,
                    collection_was_cleared: c.collection_was_cleared,
                }; // Throws
                if c.collection_root_was_deleted {
                    *previous = None;
                } else if let Some(previous) = previous {
                    previous.transaction.advance_read(None, transaction_of(&**current).version_id()); // Throws
                }
                changes
            };
            callback(changes) // Throws
        };
        self.add_notification_callback(Arc::new(handler), key_paths) // Throws
    }
}
