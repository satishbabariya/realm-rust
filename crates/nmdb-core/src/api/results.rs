//! What a query found.

use core::marker::PhantomData;

use super::error::{attempt, run, Error, Result};
use super::iter::{Iter, Source};
use super::object::Object;
use super::value::{convert, FromValue, Value};
use super::watch::{converting, Changes, Watch};
use crate::error;
use crate::error_codes::code;
use crate::object_store::results::Results as CoreResults;
use crate::object_store::shared_database::DatabaseRef;
use crate::types::Mixed;

/// The objects that a query found, for reading. The query runs when something asks for them.
pub struct Results<'a> {
    database: &'a DatabaseRef,
    results: CoreResults,
    /// The results change when they are found, so they are for one thread.
    thread: PhantomData<*const ()>,
}

impl<'a> Results<'a> {
    /// `results` must be of the database.
    pub(super) fn new(database: &'a DatabaseRef, results: CoreResults) -> Self {
        Results { database, results, thread: PhantomData }
    }

    pub fn len(&self) -> Result<usize> {
        attempt(|| self.results.len())
    }

    pub fn is_empty(&self) -> Result<bool> {
        self.len().map(|len| len == 0)
    }

    /// The object at `index`. Fails if there is none.
    pub fn get(&self, index: usize) -> Result<Object<'a>> {
        run(|| self.results.object(index)).map(|obj| Object::new(self.database, obj))
    }

    pub fn first(&self) -> Result<Option<Object<'a>>> {
        if self.is_empty()? { Ok(None) } else { self.get(0).map(Some) }
    }

    /// Finds what changes in the results: which objects come, go or change. A change in an object that a link of these objects
    /// leads to counts too, up to four links away.
    pub fn watch(&self) -> Result<Watch<Changes>> {
        Watch::new(attempt(|| self.results.clone())?, |results, receive| {
            results.add_notification_callback(converting(receive, Changes::new), None) // Throws
        })
    }

    /// The smallest value of a property. `None` if there is none.
    pub fn min<'r, T: FromValue<'r>>(&'r self, property: &str) -> Result<Option<T>> {
        self.aggregate(property, CoreResults::min)
    }

    /// The largest value of a property. `None` if there is none.
    pub fn max<'r, T: FromValue<'r>>(&'r self, property: &str) -> Result<Option<T>> {
        self.aggregate(property, CoreResults::max)
    }

    /// The sum of a property: an `i64` for integers, a [`Decimal`](super::Decimal) for these and for values of any type, and otherwise
    /// an `f64`. It is 0 if there are no values.
    pub fn sum<'r, T: FromValue<'r>>(&'r self, property: &str) -> Result<T> {
        self.aggregate(property, CoreResults::sum)?.map_or_else(|| convert(Value::Int(0)), Ok)
    }

    /// The average of a property: a [`Decimal`](super::Decimal) for these and for values of any type, and otherwise an `f64`. `None` if
    /// there are no values.
    pub fn average<'r, T: FromValue<'r>>(&'r self, property: &str) -> Result<Option<T>> {
        self.aggregate(property, CoreResults::average)
    }

    fn aggregate<'r, T: FromValue<'r>>(
        &'r self,
        name: &str,
        aggregate: impl FnOnce(&'r CoreResults, i64) -> core::result::Result<Option<Mixed<'r>>, error::Error>,
    ) -> Result<Option<T>> {
        let column = attempt(|| {
            let schema = self.database.schema();
            let class = schema.find_table(self.results.table().table().key())?;
            let column = class.persisted_properties.iter().find(|property| *property.name == *name.as_bytes())?;
            Some(column.column_key)
        })?;
        let Some(column) = column else {
            return Err(Error::new(code::InvalidProperty, format!("The class has no property {name:?}")));
        };
        let value = run(|| aggregate(&self.results, column))?;
        convert(Value::from_mixed(value.unwrap_or(Mixed::Null), 0)?)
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
