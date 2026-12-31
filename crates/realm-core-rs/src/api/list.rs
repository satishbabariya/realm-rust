//! Lists.

use core::marker::PhantomData;

use super::error::{attempt, Error, Result};
use super::iter::{Iter, Source};
use super::value::{convert, FromValue, Value};
use crate::c_api::conversion::check_value_assignable;
use crate::error_codes::code;
use crate::obj::Obj;
use crate::object_store::collection::{Collection, List as CoreList};
use crate::object_store::object_schema::Property;
use crate::object_store::shared_realm::RealmRef;

/// The list of a property, for reading. It borrows the realm.
pub struct List<'a> {
    list: CoreList,
    /// The key of the class that links are to.
    target: u32,
    realm: PhantomData<&'a RealmRef>,
}

impl<'a> List<'a> {
    /// `property` must be one of the object, and that one of the realm. Can throw.
    pub(super) fn new(realm: &'a RealmRef, obj: &Obj, property: &Property) -> Result<Self> {
        if !property.property_type.is_array() {
            let name = String::from_utf8_lossy(&property.name);
            return Err(Error::new(code::TypeMismatch, format!("The property {name:?} has no list")));
        }
        let list: CoreList = Collection::of_object(realm, obj, property.column_key); // Throws
        let has_links = property.property_type.is(crate::object_store::object_schema::PropertyType::OBJECT);
        let target = if has_links { list.table().table().key() } else { 0 }; // Throws
        Ok(List { list, target, realm: PhantomData })
    }

    pub fn len(&self) -> Result<usize> {
        attempt(|| self.list.len())
    }

    pub fn is_empty(&self) -> Result<bool> {
        self.len().map(|len| len == 0)
    }

    /// The element at `index`. Fails if there is none.
    pub fn get<T: FromValue<'a>>(&self, index: usize) -> Result<T> {
        // SAFETY: as in `Object::get`.
        let value = attempt(|| unsafe { self.list.get_any(index).outliving() })?;
        convert(Value::from_mixed(value, self.target)?)
    }

    /// All elements.
    pub fn iter<T: FromValue<'a>>(&self) -> Iter<'_, Self, T> {
        Iter::new(self)
    }
}

impl<'a, T: FromValue<'a>> Source<T> for List<'a> {
    fn count(&self) -> Result<usize> {
        self.len()
    }

    fn at(&self, index: usize) -> Result<T> {
        self.get(index)
    }
}

/// The list of a property, for reading and writing.
pub struct ListMut<'a>(List<'a>);

impl<'a> ListMut<'a> {
    /// `list` must be the only one that uses the transaction.
    pub(super) fn new(list: List<'a>) -> Self {
        ListMut(list)
    }

    pub fn len(&self) -> Result<usize> {
        self.0.len()
    }

    pub fn is_empty(&self) -> Result<bool> {
        self.0.is_empty()
    }

    /// As [`List::get`]. What it returns can be used until the list changes.
    pub fn get<'b, T: FromValue<'b>>(&'b self, index: usize) -> Result<T> {
        let list: &List<'b> = &self.0;
        list.get(index)
    }

    /// Adds a value at the end.
    pub fn push<'v>(&mut self, value: impl Into<Value<'v>>) -> Result<()> {
        self.insert(self.0.len()?, value)
    }

    pub fn insert<'v>(&mut self, index: usize, value: impl Into<Value<'v>>) -> Result<()> {
        let value = value.into().to_mixed();
        attempt(|| {
            check_value_assignable(&self.0.list, &value); // Throws
            self.0.list.insert_any(index, value) // Throws
        })
    }

    pub fn set<'v>(&mut self, index: usize, value: impl Into<Value<'v>>) -> Result<()> {
        let value = value.into().to_mixed();
        attempt(|| {
            check_value_assignable(&self.0.list, &value); // Throws
            self.0.list.set_any(index, value) // Throws
        })
    }

    pub fn remove(&mut self, index: usize) -> Result<()> {
        attempt(|| self.0.list.remove(index))
    }

    pub fn clear(&mut self) -> Result<()> {
        attempt(|| self.0.list.remove_all())
    }
}
