//! Lists, sets and dictionaries.

use core::ops::Deref;

use super::error::{attempt, run, Error, Result};
use super::iter::{Iter, Source};
use super::object::{not_embedded, Object, ObjectMut};
use super::value::{convert, FromValue, Value};
use super::watch::{converting, Changes, KeyChanges, Watch};
use crate::dictionary::validate_key;
use crate::error;
use crate::error_codes::code;
use crate::obj::Obj;
use crate::object_store::collection::{
    Accessor, Collection, Dictionary as CoreDictionary, Kind, List as CoreList, Set as CoreSet,
};
use crate::object_store::object_schema::{Property, PropertyType};
use crate::object_store::shared_database::DatabaseRef;
use crate::object_store::values::{check_value_assignable, is_value_assignable};
use crate::path_element::PathElement;
use crate::types::Mixed;

/// The accessor for a collection of an object of the database. Can throw.
fn accessor<T: Accessor>(database: &DatabaseRef, obj: &Obj, property: &Property, flag: u16) -> Result<T> {
    let is_any = !property.property_type.has(PropertyType::COLLECTION) && property.property_type.is(PropertyType::MIXED);
    let found = if is_any {
        is_kind(&obj.value(property.column_key), T::KIND) // Throws
    } else {
        property.property_type.has(flag)
    };
    if !found {
        let message = format!("The property {:?} has no {}", String::from_utf8_lossy(&property.name), name_of(T::KIND));
        return Err(Error::new(code::TypeMismatch, message));
    }
    Ok(Collection::of_object(database, obj, property.column_key)) // Throws
}

fn is_kind(value: &Mixed, kind: Kind) -> bool {
    matches!((value, kind), (Mixed::List(_), Kind::List) | (Mixed::Dictionary(_), Kind::Dictionary))
}

fn name_of(kind: Kind) -> &'static str {
    match kind {
        Kind::List => "list",
        Kind::Set => "set",
        Kind::Dictionary => "dictionary",
    }
}

/// An accessor whose database is borrowed during `'a`.
struct Borrowed<'a, C> {
    core: C,
    database: &'a DatabaseRef,
}

impl<'a, C> Borrowed<'a, C> {
    /// Values of the collection.
    fn values<const N: usize>(
        &self,
        read: impl for<'c> FnOnce(&'c C) -> core::result::Result<Option<[Mixed<'c>; N]>, error::Error>,
    ) -> Result<Option<[Value<'a>; N]>> {
        let Some(values) = run(|| read(&self.core))? else { return Ok(None) };
        let mut result = [Value::Null; N];
        for (result, value) in result.iter_mut().zip(values) {
            // SAFETY: the data is in the file or in the memory of the database. It stays there as long as the database is borrowed,
            // because only what has the database alone writes to it or goes to another version.
            *result = Value::from_mixed(unsafe { value.outliving() }, 0)?;
        }
        Ok(Some(result))
    }

    /// The value of the collection that `read` returns.
    fn value<T: FromValue<'a>>(
        &self,
        read: impl for<'c> FnOnce(&'c C) -> core::result::Result<Mixed<'c>, error::Error>,
    ) -> Result<T> {
        let values = self.values(|core| Ok(Some([read(core)?])))?;
        convert(values.map_or(Value::Null, |[value]| value))
    }
}

impl<'a, C: Deref<Target = Collection>> Borrowed<'a, C> {
    /// The list or dictionary that is the element with this `value`.
    fn nested<T: Accessor>(&self, element: &PathElement, value: &Mixed) -> Result<Borrowed<'a, T>> {
        if !is_kind(value, T::KIND) {
            return Err(Error::new(code::TypeMismatch, format!("The element is no {}", name_of(T::KIND))));
        }
        attempt(|| self.core.nested(element)).map(|core| Borrowed { core, database: self.database })
    }

    /// An embedded object that `create` adds to the collection. The caller must have the transaction alone.
    fn embedded(&self, create: impl FnOnce(&C) -> core::result::Result<Obj, error::Error>) -> Result<ObjectMut<'_>> {
        if !self.core.is_embedded() {
            return Err(not_embedded());
        }
        run(|| create(&self.core)).map(|obj| ObjectMut::new(Object::new(self.database, obj)))
    }
}

/// The object that `value` is a link to.
fn linked<'a>(database: &'a DatabaseRef, value: Value) -> Result<Object<'a>> {
    let Value::Link(key) = value else {
        return Err(Error::new(code::TypeMismatch, "The element is no link to an object"));
    };
    attempt(|| {
        let table = database.transaction().group().table_ref(key.class); // Throws
        Object::new(database, table.table().clusters.get(key.key)) // Throws
    })
}

macro_rules! collection {
    ($name:ident, $mut:ident, $core:ty, $kind:ident, $text:literal) => {
        #[doc = concat!("The ", $text, " of a property, for reading. It borrows the database.")]
        pub struct $name<'a>(Borrowed<'a, $core>);

        impl<'a> $name<'a> {
            /// `property` must be one of the object, and that one of the database. Can throw.
            pub(super) fn new(database: &'a DatabaseRef, obj: &Obj, property: &Property) -> Result<Self> {
                let core = accessor(database, obj, property, PropertyType::$kind)?; // Throws
                Ok(Self(Borrowed { core, database }))
            }

            pub fn len(&self) -> Result<usize> {
                attempt(|| self.0.core.len())
            }

            pub fn is_empty(&self) -> Result<bool> {
                self.len().map(|len| len == 0)
            }
        }

        #[doc = concat!("The ", $text, " of a property, for changes. It borrows the object, and with it the transaction.")]
        pub struct $mut<'a>($name<'a>);

        impl<'a> $mut<'a> {
            /// The argument must be the only one that uses the transaction.
            pub(super) fn new(collection: $name<'a>) -> Self {
                Self(collection)
            }

            #[doc = concat!("The ", $text, " for reading. What it returns can be used until the next change.")]
            pub fn view(&self) -> &$name<'_> {
                &self.0
            }

            /// Removes all elements. Objects that they are links to stay, if they are not embedded.
            pub fn clear(&mut self) -> Result<()> {
                attempt(|| self.0.0.core.remove_all())
            }
        }
    };
}
collection!(List, ListMut, CoreList, ARRAY, "list");
collection!(Set, SetMut, CoreSet, SET, "set");
collection!(Dictionary, DictionaryMut, CoreDictionary, DICTIONARY, "dictionary");

impl<'a> List<'a> {
    /// Finds what changes in the list: which elements come, go or change. A change in an object that a link of the elements leads
    /// to counts too, up to four links away.
    pub fn watch(&self) -> Result<Watch<Changes>> {
        Watch::new(self.0.core.clone(), |list, receive| {
            list.add_notification_callback(converting(receive, Changes::new), None) // Throws
        })
    }

    /// The element at `index`. Fails if there is none.
    pub fn get<T: FromValue<'a>>(&self, index: usize) -> Result<T> {
        self.0.value(|core| core.get_any(index))
    }

    /// The object that the element at `index` is a link to.
    pub fn object(&self, index: usize) -> Result<Object<'a>> {
        match run(|| self.0.core.object(index))? {
            Some(obj) => Ok(Object::new(self.0.database, obj)),
            // The elements are not links to objects of one class, but one of any type can be a link.
            None => linked(self.0.database, self.get(index)?),
        }
    }

    /// Where a value is for the first time.
    pub fn index_of<'v>(&self, value: impl Into<Value<'v>>) -> Result<Option<usize>> {
        let value = value.into().to_mixed()?;
        run(|| {
            let index =
                if is_value_assignable(&self.0.core, &value)? { self.0.core.find_any(value) } else { usize::MAX }; // Throws
            Ok((index < self.0.core.len()).then_some(index))
        })
    }

    /// The list that is the element at `index`, in a list of values of any type.
    pub fn list(&self, index: usize) -> Result<List<'a>> {
        self.nested(index).map(List)
    }

    /// The dictionary that is the element at `index`, in a list of values of any type.
    pub fn dictionary(&self, index: usize) -> Result<Dictionary<'a>> {
        self.nested(index).map(Dictionary)
    }

    fn nested<T: Accessor>(&self, index: usize) -> Result<Borrowed<'a, T>> {
        let value = run(|| self.0.core.get_any(index))?;
        self.0.nested(&PathElement::index(index), &value)
    }

    pub fn iter<T: FromValue<'a>>(&self) -> Iter<'_, Self, T> {
        Iter::new(self)
    }

    /// The objects that the elements are links to.
    pub fn objects(&self) -> Iter<'_, Self, Object<'a>> {
        Iter::new(self)
    }
}

impl<'a> Source<Object<'a>> for List<'a> {
    fn count(&self) -> Result<usize> {
        self.len()
    }

    fn at(&self, index: usize) -> Result<Object<'a>> {
        self.object(index)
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

impl ListMut<'_> {
    /// Adds a value at the end.
    pub fn push<'v>(&mut self, value: impl Into<Value<'v>>) -> Result<()> {
        self.insert(self.0.len()?, value)
    }

    pub fn insert<'v>(&mut self, index: usize, value: impl Into<Value<'v>>) -> Result<()> {
        let value = value.into().to_mixed()?;
        run(|| {
            check_value_assignable(&self.0 .0.core, &value)?;
            self.0 .0.core.insert_any(index, value) // Throws
        })
    }

    pub fn set<'v>(&mut self, index: usize, value: impl Into<Value<'v>>) -> Result<()> {
        let value = value.into().to_mixed()?;
        run(|| {
            check_value_assignable(&self.0 .0.core, &value)?;
            self.0 .0.core.set_any(index, value) // Throws
        })
    }

    /// Creates an embedded object at the end.
    pub fn push_embedded(&mut self) -> Result<ObjectMut<'_>> {
        let end = self.0.len()?;
        self.insert_embedded(end)
    }

    /// Creates an embedded object at `index`.
    pub fn insert_embedded(&mut self, index: usize) -> Result<ObjectMut<'_>> {
        let len = self.0.len()?;
        if index > len {
            // The object would exist without a link to it after the error of the list.
            return Err(Error::new(code::OutOfBounds, format!("The index {index} is past the end of a list with {len} elements")));
        }
        self.0 .0.embedded(|core| core.insert_embedded(index))
    }

    /// The object that the element at `index` is a link to, for changes.
    pub fn object(&mut self, index: usize) -> Result<ObjectMut<'_>> {
        self.0.object(index).map(ObjectMut::new)
    }

    /// The list that is the element at `index`, for changes.
    pub fn list(&mut self, index: usize) -> Result<ListMut<'_>> {
        self.0.list(index).map(ListMut)
    }

    /// The dictionary that is the element at `index`, for changes.
    pub fn dictionary(&mut self, index: usize) -> Result<DictionaryMut<'_>> {
        self.0.dictionary(index).map(DictionaryMut)
    }

    /// Inserts an empty list, into a list of values of any type.
    pub fn insert_list(&mut self, index: usize) -> Result<ListMut<'_>> {
        run(|| self.0 .0.core.insert_collection(&PathElement::index(index), Kind::List))?;
        self.list(index)
    }

    /// Inserts an empty dictionary, into a list of values of any type.
    pub fn insert_dictionary(&mut self, index: usize) -> Result<DictionaryMut<'_>> {
        run(|| self.0 .0.core.insert_collection(&PathElement::index(index), Kind::Dictionary))?;
        self.dictionary(index)
    }

    pub fn remove(&mut self, index: usize) -> Result<()> {
        run(|| self.0 .0.core.remove(index))
    }
}

impl<'a> Set<'a> {
    /// Finds what changes in the set: which elements come, go or change. A change in an object that a link of the elements leads
    /// to counts too, up to four links away.
    pub fn watch(&self) -> Result<Watch<Changes>> {
        Watch::new(self.0.core.clone(), |set, receive| {
            set.add_notification_callback(converting(receive, Changes::new), None) // Throws
        })
    }

    pub fn contains<'v>(&self, value: impl Into<Value<'v>>) -> Result<bool> {
        let value = value.into().to_mixed()?;
        run(|| Ok(is_value_assignable(&self.0.core, &value)? && self.0.core.find_any(value) < self.0.core.len()))
    }

    /// The elements, in the order of the file.
    pub fn iter<T: FromValue<'a>>(&self) -> Iter<'_, Self, T> {
        Iter::new(self)
    }

    /// The objects that the elements are links to.
    pub fn objects(&self) -> Iter<'_, Self, Object<'a>> {
        Iter::new(self)
    }
}

impl<'a> Source<Object<'a>> for Set<'a> {
    fn count(&self) -> Result<usize> {
        self.len()
    }

    fn at(&self, index: usize) -> Result<Object<'a>> {
        linked(self.0.database, self.0.value(|core| core.get_any(index))?)
    }
}

impl<'a, T: FromValue<'a>> Source<T> for Set<'a> {
    fn count(&self) -> Result<usize> {
        self.len()
    }

    fn at(&self, index: usize) -> Result<T> {
        self.0.value(|core| core.get_any(index))
    }
}

impl SetMut<'_> {
    /// Adds a value. False if the set has it already.
    pub fn insert<'v>(&mut self, value: impl Into<Value<'v>>) -> Result<bool> {
        let value = value.into().to_mixed()?;
        run(|| {
            check_value_assignable(&self.0 .0.core, &value)?;
            Ok(self.0 .0.core.insert_any(value)?.ok)
        })
    }

    /// Removes a value. False if the set does not have it.
    pub fn remove<'v>(&mut self, value: impl Into<Value<'v>>) -> Result<bool> {
        let value = value.into().to_mixed()?;
        run(|| {
            check_value_assignable(&self.0 .0.core, &value)?;
            Ok(self.0 .0.core.remove_any(value).ok) // Throws
        })
    }
}

impl<'a> Dictionary<'a> {
    /// Finds which keys come, go or get another value. A change in an object that a link of the values leads to counts too, up to
    /// four links away.
    pub fn watch(&self) -> Result<Watch<KeyChanges>> {
        Watch::new(self.0.core.clone(), |dictionary, receive| {
            let receive = move |changes| receive(KeyChanges::new(changes));
            dictionary.add_key_based_notification_callback(receive, None) // Throws
        })
    }

    /// The value for a key.
    pub fn get<T: FromValue<'a>>(&self, key: &str) -> Result<Option<T>> {
        let value = self.0.values(|core| Ok(core.try_get_any(Some(key.as_bytes())).map(|value| [value])))?;
        value.map(|[value]| convert(value)).transpose()
    }

    /// The list that is the value for a key, in a dictionary with values of any type.
    pub fn list(&self, key: &str) -> Result<Option<List<'a>>> {
        Ok(self.nested(key)?.map(List))
    }

    /// The object that the value for a key is a link to. `None` if the dictionary does not have the key, or if the value is null.
    pub fn object(&self, key: &str) -> Result<Option<Object<'a>>> {
        let value: Option<Option<Value>> = self.get(key)?;
        value.flatten().map(|value| linked(self.0.database, value)).transpose()
    }

    /// The dictionary that is the value for a key, in a dictionary with values of any type.
    pub fn dictionary(&self, key: &str) -> Result<Option<Dictionary<'a>>> {
        Ok(self.nested(key)?.map(Dictionary))
    }

    fn nested<T: Accessor>(&self, key: &str) -> Result<Option<Borrowed<'a, T>>> {
        let value = attempt(|| self.0.core.try_get_any(Some(key.as_bytes())))?;
        value.map(|value| PathElement::with_key(key.as_bytes(), |element| self.0.nested(element, &value))).transpose()
    }

    pub fn contains_key(&self, key: &str) -> Result<bool> {
        attempt(|| self.0.core.contains(Some(key.as_bytes())))
    }

    /// The keys and their values, in the order of the file.
    pub fn iter<T: FromValue<'a>>(&self) -> Iter<'_, Self, (&'a str, T)> {
        Iter::new(self)
    }
}

impl<'a, T: FromValue<'a>> Source<(&'a str, T)> for Dictionary<'a> {
    fn count(&self) -> Result<usize> {
        self.len()
    }

    fn at(&self, index: usize) -> Result<(&'a str, T)> {
        let [key, value] = self
            .0
            .values(|core| {
                let (key, value) = core.pair(index)?;
                Ok(Some([Mixed::text(key), value]))
            })?
            .unwrap_or([Value::Null; 2]);
        Ok((convert(key)?, convert(value)?))
    }
}

impl DictionaryMut<'_> {
    /// Sets the value for a key. True if the key is new.
    pub fn insert<'v>(&mut self, key: &str, value: impl Into<Value<'v>>) -> Result<bool> {
        let value = value.into().to_mixed()?;
        run(|| {
            check_value_assignable(&self.0 .0.core, &value)?;
            self.0 .0.core.insert_any(Some(key.as_bytes()), value).map(|(_, is_new)| is_new)
        })
    }

    /// Creates an embedded object as the value for a key.
    pub fn insert_embedded(&mut self, key: &str) -> Result<ObjectMut<'_>> {
        self.0 .0.embedded(|core| {
            // The object would exist without a link to it after the error of the dictionary.
            validate_key(&Mixed::String(key.as_bytes()))?;
            core.insert_embedded(Some(key.as_bytes())) // Throws
        })
    }

    /// The list that is the value for a key, for changes.
    pub fn list(&mut self, key: &str) -> Result<Option<ListMut<'_>>> {
        Ok(self.0.list(key)?.map(ListMut))
    }

    /// The dictionary that is the value for a key, for changes.
    pub fn dictionary(&mut self, key: &str) -> Result<Option<DictionaryMut<'_>>> {
        Ok(self.0.dictionary(key)?.map(DictionaryMut))
    }

    /// Makes a list the value for a key, in a dictionary with values of any type. The list is empty, unless the value was a list
    /// before: then that stays.
    pub fn insert_list(&mut self, key: &str) -> Result<ListMut<'_>> {
        self.insert_nested(key).map(List).map(ListMut)
    }

    /// Makes a dictionary the value for a key, in a dictionary with values of any type. The dictionary is empty, unless the value
    /// was a dictionary before: then that stays.
    pub fn insert_dictionary(&mut self, key: &str) -> Result<DictionaryMut<'_>> {
        self.insert_nested(key).map(Dictionary).map(DictionaryMut)
    }

    fn insert_nested<T: Accessor>(&mut self, key: &str) -> Result<Borrowed<'_, T>> {
        let dictionary = &self.0.0;
        PathElement::with_key(key.as_bytes(), |element| {
            run(|| {
                dictionary.core.insert_collection(element, T::KIND)?;
                Ok(dictionary.core.nested(element)) // Throws
            })
        })
        .map(|core| Borrowed { core, database: dictionary.database })
    }

    /// Removes a key with its value. False if the dictionary does not have it.
    pub fn remove(&mut self, key: &str) -> Result<bool> {
        run(|| self.0 .0.core.try_erase(Some(key.as_bytes())))
    }
}
