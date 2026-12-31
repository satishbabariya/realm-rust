//! Lists, sets and dictionaries.

use core::marker::PhantomData;

use super::error::{attempt, Error, Result};
use super::iter::{Iter, Source};
use super::value::{convert, FromValue, Value};
use crate::c_api::conversion::{check_value_assignable, is_value_assignable};
use crate::error_codes::code;
use crate::obj::Obj;
use crate::object_store::collection::{Accessor, Collection, Dictionary as CoreDictionary, List as CoreList, Set as CoreSet};
use crate::object_store::object_schema::{Property, PropertyType};
use crate::object_store::shared_realm::RealmRef;
use crate::types::Mixed;

/// The accessor for a collection of an object of the realm. Can throw.
fn accessor<T: Accessor>(realm: &RealmRef, obj: &Obj, property: &Property, kind: u16, kind_name: &str) -> Result<T> {
    if !property.property_type.has(kind) {
        let name = String::from_utf8_lossy(&property.name);
        return Err(Error::new(code::TypeMismatch, format!("The property {name:?} has no {kind_name}")));
    }
    Ok(Collection::of_object(realm, obj, property.column_key)) // Throws
}

/// An accessor whose realm is borrowed during `'a`.
struct Borrowed<'a, C> {
    core: C,
    realm: PhantomData<&'a RealmRef>,
}

impl<'a, C> Borrowed<'a, C> {
    /// Values of the collection.
    fn values<const N: usize>(
        &self,
        read: impl for<'c> FnOnce(&'c C) -> Option<[Mixed<'c>; N]>,
    ) -> Result<Option<[Value<'a>; N]>> {
        let Some(values) = attempt(|| read(&self.core))? else { return Ok(None) };
        let mut result = [Value::Null; N];
        for (result, value) in result.iter_mut().zip(values) {
            // SAFETY: the data is in the file or in the memory of the realm. It stays there as long as the realm is borrowed,
            // because only what has the realm alone writes to it or goes to another version.
            *result = Value::from_mixed(unsafe { value.outliving() }, 0)?;
        }
        Ok(Some(result))
    }

    /// The value of the collection that `read` returns.
    fn value<T: FromValue<'a>>(&self, read: impl for<'c> FnOnce(&'c C) -> Mixed<'c>) -> Result<T> {
        let values = self.values(|core| Some([read(core)]))?;
        convert(values.map_or(Value::Null, |[value]| value))
    }
}

macro_rules! collection {
    ($name:ident, $mut:ident, $core:ty, $kind:ident, $text:literal) => {
        #[doc = concat!("The ", $text, " of a property, for reading. It borrows the realm.")]
        pub struct $name<'a>(Borrowed<'a, $core>);

        impl<'a> $name<'a> {
            /// `property` must be one of the object, and that one of the realm. Can throw.
            pub(super) fn new(realm: &'a RealmRef, obj: &Obj, property: &Property) -> Result<Self> {
                let core = accessor(realm, obj, property, PropertyType::$kind, $text)?; // Throws
                Ok(Self(Borrowed { core, realm: PhantomData }))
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

            /// Removes all elements. Objects that they are links to stay.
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
    /// The element at `index`. Fails if there is none.
    pub fn get<T: FromValue<'a>>(&self, index: usize) -> Result<T> {
        self.0.value(|core| core.get_any(index))
    }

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

impl ListMut<'_> {
    /// Adds a value at the end.
    pub fn push<'v>(&mut self, value: impl Into<Value<'v>>) -> Result<()> {
        self.insert(self.0.len()?, value)
    }

    pub fn insert<'v>(&mut self, index: usize, value: impl Into<Value<'v>>) -> Result<()> {
        let value = value.into().to_mixed();
        attempt(|| {
            check_value_assignable(&self.0.0.core, &value); // Throws
            self.0.0.core.insert_any(index, value) // Throws
        })
    }

    pub fn set<'v>(&mut self, index: usize, value: impl Into<Value<'v>>) -> Result<()> {
        let value = value.into().to_mixed();
        attempt(|| {
            check_value_assignable(&self.0.0.core, &value); // Throws
            self.0.0.core.set_any(index, value) // Throws
        })
    }

    pub fn remove(&mut self, index: usize) -> Result<()> {
        attempt(|| self.0.0.core.remove(index))
    }
}

impl<'a> Set<'a> {
    pub fn contains<'v>(&self, value: impl Into<Value<'v>>) -> Result<bool> {
        let value = value.into().to_mixed();
        attempt(|| is_value_assignable(&self.0.core, &value) && self.0.core.find_any(value) < self.0.core.len())
    }

    /// The elements, in the order of the file.
    pub fn iter<T: FromValue<'a>>(&self) -> Iter<'_, Self, T> {
        Iter::new(self)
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
        let value = value.into().to_mixed();
        attempt(|| {
            check_value_assignable(&self.0.0.core, &value); // Throws
            self.0.0.core.insert_any(value).ok // Throws
        })
    }

    /// Removes a value. False if the set does not have it.
    pub fn remove<'v>(&mut self, value: impl Into<Value<'v>>) -> Result<bool> {
        let value = value.into().to_mixed();
        attempt(|| {
            check_value_assignable(&self.0.0.core, &value); // Throws
            self.0.0.core.remove_any(value).ok // Throws
        })
    }
}

impl<'a> Dictionary<'a> {
    /// The value for a key.
    pub fn get<T: FromValue<'a>>(&self, key: &str) -> Result<Option<T>> {
        let value = self.0.values(|core| core.try_get_any(Some(key.as_bytes())).map(|value| [value]))?;
        value.map(|[value]| convert(value)).transpose()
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
        let [key, value] = self.0.values(|core| {
            let (key, value) = core.pair(index);
            Some([Mixed::text(key), value])
        })?.unwrap_or([Value::Null; 2]);
        Ok((convert(key)?, convert(value)?))
    }
}

impl DictionaryMut<'_> {
    /// Sets the value for a key. True if the key is new.
    pub fn insert<'v>(&mut self, key: &str, value: impl Into<Value<'v>>) -> Result<bool> {
        let value = value.into().to_mixed();
        attempt(|| {
            check_value_assignable(&self.0.0.core, &value); // Throws
            self.0.0.core.insert_any(Some(key.as_bytes()), value).1 // Throws
        })
    }

    /// Removes a key with its value. False if the dictionary does not have it.
    pub fn remove(&mut self, key: &str) -> Result<bool> {
        attempt(|| self.0.0.core.try_erase(Some(key.as_bytes())))
    }
}
