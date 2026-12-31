//! What changed in a database.

use core::marker::PhantomData;
use core::mem::take;
use std::sync::{Arc, Mutex, PoisonError};

use super::error::{run, Result};
use crate::error;
use crate::object_store::collection_change_builder::CollectionChangeSet;
use crate::object_store::collection_notifier::{Callback, NotificationToken};
use crate::object_store::dictionary::DictionaryChangeSet;
use crate::object_store::index_set::IndexSet;

/// Finds what changes in results, a collection or an object, until it is dropped. It is made by the methods `watch`.
///
/// It does not borrow the database, but the database stays open as long as it exists. New changes are there after
/// [`Database::refresh`](super::Database::refresh), and at the start of a transaction if another one was there in between.
/// [`changes`](Self::changes) returns them.
pub struct Watch<C> {
    /// It is dropped first: then nothing calls the function that adds changes.
    _token: NotificationToken,
    /// What is watched. The changes are only found as long as this exists.
    _target: Box<dyn core::any::Any>,
    received: Received<C>,
    /// The target is for the thread of the database.
    thread: PhantomData<*const ()>,
}

/// The changes that nobody has asked for yet.
type Received<C> = Arc<Mutex<Vec<C>>>;

impl<C> Watch<C> {
    /// Calls `add` with the target, and a function that `add` gives to the target.
    pub(super) fn new<T: 'static>(
        mut target: T,
        add: impl FnOnce(&mut T, Box<dyn Fn(C) + Send + Sync>) -> core::result::Result<NotificationToken, error::Error>,
    ) -> Result<Self>
    where
        C: Send + 'static,
    {
        let received = Received::default();
        let receiver = received.clone();
        let receive = move |changes| receiver.lock().unwrap_or_else(PoisonError::into_inner).push(changes);
        let token = run(|| add(&mut target, Box::new(receive)))?;
        Ok(Watch { _token: token, _target: Box::new(target), received, thread: PhantomData })
    }

    /// The changes since the last call, the oldest first. There can be several if the database went to newer versions several times.
    ///
    /// The very first element has no changes. It is for the version from which the later changes count, so this is the time to
    /// read everything: another thread may have changed something after the call of `watch`.
    pub fn changes(&mut self) -> Vec<C> {
        take(&mut *self.received.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// A callback for the notifier that converts the changes.
pub(super) fn converting<C: 'static>(
    receive: Box<dyn Fn(C) + Send + Sync>,
    convert: impl Fn(&CollectionChangeSet) -> C + Send + Sync + 'static,
) -> Callback {
    Arc::new(move |changes| receive(convert(changes)))
}

/// What changed in results, a list or a set. An element is an index, and an object that changed is in `modifications`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Changes {
    /// Where the elements were that are gone.
    pub deletions: Vec<usize>,
    /// Where new elements are now.
    pub insertions: Vec<usize>,
    /// Where the elements that changed were before.
    pub modifications: Vec<usize>,
    /// Where the elements that changed are now.
    pub new_modifications: Vec<usize>,
    /// Elements that have another place: where they were and where they are now. Both are in `deletions` and `insertions` too.
    pub moves: Vec<(usize, usize)>,
    /// The object with the collection is deleted, so there will be no more changes.
    pub is_deleted: bool,
}

impl Changes {
    pub(super) fn new(changes: &CollectionChangeSet) -> Self {
        let indexes = |set: &IndexSet| set.iter().collect();
        Changes {
            deletions: indexes(&changes.deletions),
            insertions: indexes(&changes.insertions),
            modifications: indexes(&changes.modifications),
            new_modifications: indexes(&changes.modifications_new),
            moves: changes.moves.iter().map(|part| (part.from, part.to)).collect(),
            is_deleted: changes.collection_root_was_deleted,
        }
    }

    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What changed in a dictionary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyChanges {
    pub deletions: Vec<String>,
    pub insertions: Vec<String>,
    pub modifications: Vec<String>,
    /// The object with the dictionary is deleted, so there will be no more changes.
    pub is_deleted: bool,
}

impl KeyChanges {
    pub(super) fn new(changes: DictionaryChangeSet) -> Self {
        let texts = |keys: Vec<Vec<u8>>| keys.iter().map(|key| String::from_utf8_lossy(key).into_owned()).collect();
        KeyChanges {
            deletions: texts(changes.deletions),
            insertions: texts(changes.insertions),
            modifications: texts(changes.modifications),
            is_deleted: changes.collection_root_was_deleted,
        }
    }

    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What changed in an object.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObjectChanges {
    /// The names of the properties with another value, or with a change in their collection.
    pub properties: Vec<String>,
    /// The object is deleted, so there will be no more changes.
    pub is_deleted: bool,
}

impl ObjectChanges {
    /// `names` are the columns of the class with the names of their properties.
    pub(super) fn new(changes: &CollectionChangeSet, names: &[(i64, String)]) -> Self {
        let changed = names.iter().filter(|(column, _)| changes.columns.contains_key(column));
        ObjectChanges {
            properties: changed.map(|(_, name)| name.clone()).collect(),
            is_deleted: !changes.deletions.is_empty(),
        }
    }

    /// Whether nothing changed.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}
