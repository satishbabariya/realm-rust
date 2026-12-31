//! What a query found.

use core::marker::PhantomData;

use super::error::{attempt, Result};
use super::iter::{Iter, Source};
use super::object::Object;
use crate::object_store::results::Results as CoreResults;
use crate::object_store::shared_realm::RealmRef;

/// The objects that a query found, for reading. The query runs when something asks for them.
pub struct Results<'a> {
    realm: &'a RealmRef,
    results: CoreResults,
    /// The results change when they are found, so they are for one thread.
    thread: PhantomData<*const ()>,
}

impl<'a> Results<'a> {
    /// `results` must be of the realm.
    pub(super) fn new(realm: &'a RealmRef, results: CoreResults) -> Self {
        Results { realm, results, thread: PhantomData }
    }

    pub fn len(&self) -> Result<usize> {
        attempt(|| self.results.len())
    }

    pub fn is_empty(&self) -> Result<bool> {
        self.len().map(|len| len == 0)
    }

    /// The object at `index`. Fails if there is none.
    pub fn get(&self, index: usize) -> Result<Object<'a>> {
        attempt(|| self.results.object(index)).map(|obj| Object::new(self.realm, obj))
    }

    pub fn first(&self) -> Result<Option<Object<'a>>> {
        if self.is_empty()? { Ok(None) } else { self.get(0).map(Some) }
    }

    /// Deletes the objects.
    pub(super) fn clear(&self) -> Result<()> {
        attempt(|| self.results.clear())
    }

    pub fn iter(&self) -> Iter<'_, Self, Object<'a>> {
        Iter::new(self)
    }
}

impl<'r, 'a> IntoIterator for &'r Results<'a> {
    type Item = Result<Object<'a>>;
    type IntoIter = Iter<'r, Results<'a>, Object<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> Source<Object<'a>> for Results<'a> {
    fn count(&self) -> Result<usize> {
        self.len()
    }

    fn at(&self, index: usize) -> Result<Object<'a>> {
        self.get(index)
    }
}
