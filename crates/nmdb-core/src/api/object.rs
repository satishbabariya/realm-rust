//! Objects.

use core::marker::PhantomData;

use super::error::{attempt, Error, Result};
use super::collections::{Dictionary, DictionaryMut, List, ListMut, Set, SetMut};
use super::value::{convert, FromValue, Value};
use super::watch::{converting, ObjectChanges, Watch};
use crate::collection::base::CollectionType;
use crate::error_codes::code;
use crate::obj::Obj;
use crate::object_store::object::Object as CoreObject;
use crate::object_store::object_schema::{Property, PropertyType};
use crate::object_store::shared_database::DatabaseRef;
use crate::object_store::values::check_value_assignable_in;
use crate::types::Mixed;

/// What finds an object again, also after a write. It is no promise that the object still exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ObjectKey {
    pub(super) class: u32,
    pub(super) key: i64,
}

/// An object, for reading. It borrows the database.
#[derive(Clone)]
pub struct Object<'a> {
    pub(super) database: &'a DatabaseRef,
    obj: Obj,
}

impl<'a> Object<'a> {
    /// `obj` must be an object of the database.
    pub(super) fn new(database: &'a DatabaseRef, obj: Obj) -> Self {
        Object { database, obj }
    }

    pub fn key(&self) -> ObjectKey {
        ObjectKey { class: self.obj.table().key(), key: self.obj.key }
    }

    /// Runs `read` with the property of the class with this name.
    pub(super) fn with_property<T>(&self, name: &str, read: impl FnOnce(&Property) -> Result<T>) -> Result<T> {
        attempt(|| {
            let schema = self.database.schema();
            let class = schema.find_table(self.obj.table().key())?;
            class.persisted_properties.iter().find(|property| *property.name == *name.as_bytes()).map(read) // Throws
        })?
        .unwrap_or_else(|| Err(Error::new(code::InvalidProperty, format!("The class has no property {name:?}"))))
    }

    /// The value of a property. Texts and bytes are those in the file.
    pub fn get<T: FromValue<'a>>(&self, name: &str) -> Result<T> {
        let (value, class) = self.with_property(name, |property| {
            check_no_collection(property)?;
            let value = self.obj.value(property.column_key); // Throws
                                                             // SAFETY: the data is in the file or in the memory of the database. It stays there as long as the database is borrowed,
            // because only what has the database alone writes to it or goes to another version.
            Ok((unsafe { value.outliving() }, self.target(property, &value))) // Throws
        })?;
        convert(Value::from_mixed(value, class)?)
    }

    /// The key of the class that a link is to.
    fn target(&self, property: &Property, value: &Mixed) -> u32 {
        if !matches!(value, Mixed::Link(_)) {
            return 0;
        }
        crate::table::columns::get_link_target(self.obj.table(), property.column_key).table().key() // Throws
    }

    /// The object that a property has a link to.
    pub fn linked(&self, name: &str) -> Result<Option<Object<'a>>> {
        self.with_property(name, |property| {
            check_no_collection(property)?;
            let linked = self.obj.linked(property.column_key); // Throws
            Ok(linked.truthy().then(|| Object::new(self.database, linked)))
        })
    }

    /// The list of a property. That can be a property of any type whose value is a list now.
    pub fn list(&self, name: &str) -> Result<List<'a>> {
        self.with_property(name, |property| List::new(self.database, &self.obj, property))
        // Throws
    }

    pub fn set_of(&self, name: &str) -> Result<Set<'a>> {
        self.with_property(name, |property| Set::new(self.database, &self.obj, property))
        // Throws
    }

    /// The dictionary of a property. That can be a property of any type whose value is a dictionary now.
    pub fn dictionary(&self, name: &str) -> Result<Dictionary<'a>> {
        self.with_property(name, |property| Dictionary::new(self.database, &self.obj, property))
        // Throws
    }

    /// Finds which properties of the object change. A change in an object that a link leads to counts as one of that property, up
    /// to four links away.
    pub fn watch(&self) -> Result<Watch<ObjectChanges>> {
        let (object, names) = attempt(|| {
            let object = CoreObject::new(self.database, self.obj.clone()); // Throws
            let names: Vec<_> = object.with_schema(|class| {
                let properties = class.into_iter().flat_map(|class| class.persisted_properties.iter());
                properties.map(|property| (property.column_key, String::from_utf8_lossy(&property.name).into_owned())).collect()
            });
            (object, names)
        })?;
        Watch::new(object, |object, receive| {
            let convert = move |changes: &_| ObjectChanges::new(changes, &names);
            object.add_notification_callback(converting(receive, convert), None) // Throws
        })
    }
}

pub(super) fn not_embedded() -> Error {
    Error::new(code::IllegalOperation, "The class of the links is not an embedded one")
}

fn check_no_collection(property: &Property) -> Result<()> {
    if property.property_type.has(PropertyType::COLLECTION) {
        let name = String::from_utf8_lossy(&property.name);
        return Err(Error::new(code::TypeMismatch, format!("The property {name:?} has a list, a set or a dictionary")));
    }
    Ok(())
}

/// Two objects could have the same primary key otherwise.
fn check_not_primary(property: &Property) -> Result<()> {
    if property.is_primary {
        return Err(Error::new(code::ModifyPrimaryKey, "The primary key of an object cannot change"));
    }
    Ok(())
}

/// An object, for reading and writing. It borrows the transaction, and nothing else can use that until this is gone.
pub struct ObjectMut<'a> {
    object: Object<'a>,
    transaction: PhantomData<&'a mut ()>,
}

impl<'a> ObjectMut<'a> {
    /// `object` must be the only one that uses the transaction.
    pub(super) fn new(object: Object<'a>) -> Self {
        ObjectMut { object, transaction: PhantomData }
    }

    pub fn key(&self) -> ObjectKey {
        self.object.key()
    }

    /// The object for reading. What it returns can be used until the object changes.
    pub fn view(&self) -> &Object<'_> {
        &self.object
    }

    /// As [`Object::get`]. What it returns can be used until the object changes.
    pub fn get<'b, T: FromValue<'b>>(&'b self, name: &str) -> Result<T> {
        self.object.get(name)
    }

    /// Sets a property. Returns the object, so that more can be set.
    pub fn set<'v>(&mut self, name: &str, value: impl Into<Value<'v>>) -> Result<&mut Self> {
        let value = value.into().to_mixed()?;
        let object = &self.object;
        object.with_property(name, |property| {
            check_no_collection(property)?;
            check_not_primary(property)?;
            let table = object.obj.table(); // Throws
            check_value_assignable_in(object.database, table, property.column_key, &value).map_err(Error::of)?;
            object.obj.set_value(property.column_key, value, false).map_err(Error::of)?;
            Ok(())
        })?;
        Ok(self)
    }

    /// Creates an embedded object, which takes the place of the one that the property had.
    pub fn create_embedded(&mut self, name: &str) -> Result<ObjectMut<'_>> {
        let object = &self.object;
        let embedded = object.with_property(name, |property| {
            check_no_collection(property)?;
            let is_link = property.property_type.is(PropertyType::OBJECT);
            if !is_link || !object.obj.target_table(property.column_key).table().is_embedded() {
                return Err(not_embedded());
            }
            object.obj.create_and_set_linked(property.column_key, false).map_err(Error::of)
        })?;
        Ok(ObjectMut::new(Object::new(object.database, embedded)))
    }

    /// Adds to an integer.
    pub fn add(&mut self, name: &str, difference: i64) -> Result<&mut Self> {
        let object = &self.object;
        object.with_property(name, |property| {
            check_no_collection(property)?;
            check_not_primary(property)?;
            object.obj.add_int(property.column_key, difference).map_err(Error::of)?;
            Ok(())
        })?;
        Ok(self)
    }

    /// Makes a list the value of a property of any type. The list is empty, unless the value was a list before: then that stays.
    pub fn set_list(&mut self, name: &str) -> Result<ListMut<'_>> {
        self.set_collection(name, CollectionType::List)?;
        self.list(name)
    }

    /// Makes a dictionary the value of a property of any type. The dictionary is empty, unless the value was a dictionary before:
    /// then that stays.
    pub fn set_dictionary(&mut self, name: &str) -> Result<DictionaryMut<'_>> {
        self.set_collection(name, CollectionType::Dictionary)?;
        self.dictionary(name)
    }

    fn set_collection(&mut self, name: &str, kind: CollectionType) -> Result<()> {
        self.object.with_property(name, |property| {
            check_no_collection(property)?;
            if !property.property_type.is(PropertyType::MIXED) {
                return Err(Error::new(code::TypeMismatch, format!("The property {name:?} is not one of any type")));
            }
            self.object.obj.set_collection(property.column_key, kind).map_err(Error::of)?;
            Ok(())
        })
    }

    pub fn list(&mut self, name: &str) -> Result<ListMut<'_>> {
        self.object.list(name).map(ListMut::new)
    }

    pub fn set_of(&mut self, name: &str) -> Result<SetMut<'_>> {
        self.object.set_of(name).map(SetMut::new)
    }

    pub fn dictionary(&mut self, name: &str) -> Result<DictionaryMut<'_>> {
        self.object.dictionary(name).map(DictionaryMut::new)
    }
}
