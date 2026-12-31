//! Port of `object-store/object.cpp`: [`Object`], the accessor for an object of a `Database`.
//!
//! `Object` is an ordinary Rust type. No C++ code uses it: the C API makes a handle that owns one, and
//! hands out only its address. The exceptions that `object.cpp` has classes for are `LogicError`s here,
//! because the C API only shows the code and the message of one.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::collection_notifier::{Callback, NotificationToken, NotifierHandle};
use super::deep_change_checker::KeyPathArray;
use super::object_notifier::object_notifier;
use super::object_schema::ObjectSchema;
use super::shared_database::DatabaseRef;
use crate::error::Error;
use crate::db::p_bytes;
use crate::error_codes::code;
use crate::group::throw_no_such_table;
use crate::obj::Obj;
use crate::throw::{throw_format, Class};
use crate::transaction::import::import_obj;

/// `TableKey()`
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

// ---------------------------------------------------------------------------
// Object
// ---------------------------------------------------------------------------

/// `realm::Object`: an accessor for an object of a `Database`.
///
/// The fields are dropped in this order. The notifier is first, because it uses the others.
pub(crate) struct Object {
    notifier: Option<NotifierHandle>,
    /// `None` only if there was no object to make the accessor for.
    database: Option<DatabaseRef>,
    obj: Obj,
    /// The key of the class, with which the database has its `ObjectSchema`.
    class: u32,
}

/// The copy is for the same object, but it has no notifier.
impl Clone for Object {
    fn clone(&self) -> Self {
        Object { notifier: None, database: self.database.clone(), obj: self.obj.clone(), class: self.class }
    }
}

impl Object {
    /// `Object()`: an accessor for an object that does not exist any more.
    pub(crate) const fn detached() -> Self {
        Object { notifier: None, database: None, obj: Obj::null(), class: NULL_TABLE_KEY }
    }

    /// `Object(database, obj)`
    ///
    /// `obj` must be an object of `database`, or one without a table.
    pub(crate) fn new(database: &DatabaseRef, obj: Obj) -> Self {
        let class = if obj.truthy() { obj.table().key() } else { NULL_TABLE_KEY }; // Throws
        Object { notifier: None, database: Some(database.clone()), obj, class }
    }

    /// `Object(database, class_name, key)`. Throws if there is no such object.
    pub(crate) fn of_class(database: &DatabaseRef, class_name: &[u8], key: i64) -> Self {
        let schema = database.schema();
        let class = schema.find(class_name).unwrap_or_else(|| throw_no_such_table());
        let transaction = database.transaction(); // Throws
        let table = transaction.group().table_ref(class.table_key); // Throws
        Self::new(database, table.table().clusters.get(key)) // Throws
    }

    /// `freeze(frozen_database)`: the same object in another database, or an object without a table if it is
    /// not there.
    pub(crate) fn freeze(&self, database: &DatabaseRef) -> Self {
        let transaction = database.transaction(); // Throws
        let copy = import_obj(transaction.group(), &self.obj); // Throws
        Self::new(database, copy.unwrap_or(Obj::null())) // Throws
    }

    /// The database. The accessor must have had an object.
    pub(crate) fn database(&self) -> &DatabaseRef {
        self.database.as_ref().expect("an object has a database")
    }

    pub(crate) fn obj(&self) -> &Obj {
        &self.obj
    }

    /// `get_object_schema()`: calls `read` with the class in the schema of the database, if it is there.
    pub(crate) fn with_schema<R>(&self, read: impl FnOnce(Option<&ObjectSchema>) -> R) -> R {
        let schema = self.database.as_ref().map(|database| database.schema());
        read(schema.as_ref().and_then(|schema| schema.find_table(self.class))) // Throws
    }

    /// The name of the class. It is empty if the schema does not have the class.
    pub(crate) fn class_name(&self) -> Vec<u8> {
        self.with_schema(|class| class.map_or_else(Vec::new, |class| class.name.to_vec()))
    }

    pub(crate) fn is_frozen(&self) -> bool {
        self.database.as_ref().is_some_and(|database| database.is_frozen())
    }

    /// Whether the object still exists.
    pub(crate) fn is_valid(&self) -> bool {
        self.obj.is_valid()
    }

    /// `verify_attached()`: throws if the object does not exist any more.
    pub(crate) fn verify_attached(&self) {
        if let Some(database) = &self.database {
            database.verify_thread(); // Throws
        }
        if !self.is_valid() {
            throw_format(
                Class::LogicError,
                code::InvalidatedObject,
                c"Accessing object of type %1 which has been invalidated or deleted",
                &[p_bytes(&self.class_name())],
            );
        }
    }

    /// `add_notification_callback(callback, key_paths)`
    pub(crate) fn add_notification_callback(
        &mut self,
        callback: Callback,
        key_paths: Option<KeyPathArray>,
    ) -> Result<NotificationToken, Error> {
        self.verify_attached();
        self.database().check_notifications_available()?;
        let handle = self.notifier.take().unwrap_or_else(|| {
            let database = self.database();
            let notifier = object_notifier(database, &self.obj); // Throws
            database.coordinator().register_notifier(notifier.clone()); // Throws
            NotifierHandle::new(notifier)
        });
        Ok(self.notifier.insert(handle).notifier().add_callback(callback, key_paths))
        // Throws
    }
}
