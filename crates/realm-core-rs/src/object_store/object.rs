//! Port of `object-store/object.cpp`: [`Object`], the accessor for an object of a `Realm`.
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
use super::shared_realm::RealmRef;
use crate::db::p_bytes;
use crate::error_codes::code;
use crate::group::throw_no_such_table;
use crate::obj::Obj;
use crate::table::Table;
use crate::throw::{throw_format, Class};
use crate::transaction::group_get_table;
use crate::transaction::import::import_obj;

/// `TableKey()`
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

// ---------------------------------------------------------------------------
// Object
// ---------------------------------------------------------------------------

/// `realm::Object`: an accessor for an object of a `Realm`.
///
/// The fields are dropped in this order. The notifier is first, because it uses the others.
pub(crate) struct Object {
    notifier: Option<NotifierHandle>,
    /// `None` only if there was no object to make the accessor for.
    realm: Option<RealmRef>,
    obj: Obj,
    /// The key of the class, with which the realm has its `ObjectSchema`.
    class: u32,
}

/// The copy is for the same object, but it has no notifier.
impl Clone for Object {
    fn clone(&self) -> Self {
        Object {
            notifier: None,
            realm: self.realm.clone(),
            obj: self.obj.clone(),
            class: self.class,
        }
    }
}

impl Object {
    /// `Object()`: an accessor for an object that does not exist any more.
    pub(crate) const fn detached() -> Self {
        Object { notifier: None, realm: None, obj: Obj::null(), class: NULL_TABLE_KEY }
    }

    /// `Object(realm, obj)`
    ///
    /// # Safety
    /// `obj` must be an object of `realm`, or one without a table.
    pub(crate) unsafe fn new(realm: &RealmRef, obj: Obj) -> Self {
        let class = if obj.truthy() { obj.table().key() } else { NULL_TABLE_KEY }; // Throws
        Object { notifier: None, realm: Some(realm.clone()), obj, class }
    }

    /// `Object(realm, class_name, key)`. Throws if there is no such object.
    pub(crate) fn of_class(realm: &RealmRef, class_name: &[u8], key: i64) -> Self {
        let schema = realm.schema();
        let class = schema.find(class_name).unwrap_or_else(|| throw_no_such_table());
        let transaction = realm.transaction(); // Throws
        // SAFETY: the table and its objects are those of the realm.
        unsafe {
            let table = group_get_table(transaction.group().as_ptr(), class.table_key); // Throws
            Self::new(realm, Table::from_ref(&table).clusters.get(key)) // Throws
        }
    }

    /// `freeze(frozen_realm)`: the same object in another realm, or an object without a table if it is
    /// not there.
    pub(crate) fn freeze(&self, realm: &RealmRef) -> Self {
        let transaction = realm.transaction(); // Throws
        // SAFETY: the object is one of a transaction that is alive, and the copy is one of this transaction.
        unsafe {
            let copy = import_obj(transaction.group(), &self.obj); // Throws
            Self::new(realm, copy.unwrap_or(Obj::null())) // Throws
        }
    }

    /// The realm. The accessor must have had an object.
    pub(crate) fn realm(&self) -> &RealmRef {
        self.realm.as_ref().expect("an object has a realm")
    }

    pub(crate) fn obj(&self) -> &Obj {
        &self.obj
    }

    /// `get_object_schema()`: calls `read` with the class in the schema of the realm, if it is there.
    pub(crate) fn with_schema<R>(&self, read: impl FnOnce(Option<&ObjectSchema>) -> R) -> R {
        let schema = self.realm.as_ref().map(|realm| realm.schema());
        read(schema.as_ref().and_then(|schema| schema.find_table(self.class))) // Throws
    }

    /// The name of the class. It is empty if the schema does not have the class.
    pub(crate) fn class_name(&self) -> Vec<u8> {
        self.with_schema(|class| class.map_or_else(Vec::new, |class| class.name.to_vec()))
    }

    pub(crate) fn is_frozen(&self) -> bool {
        self.realm.as_ref().is_some_and(|realm| realm.is_frozen())
    }

    /// Whether the object still exists.
    pub(crate) fn is_valid(&self) -> bool {
        self.obj.is_valid()
    }

    /// `verify_attached()`: throws if the object does not exist any more.
    pub(crate) fn verify_attached(&self) {
        if let Some(realm) = &self.realm {
            realm.verify_thread(); // Throws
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
    ) -> NotificationToken {
        self.verify_attached();
        self.realm().verify_notifications_available(true); // Throws
        let handle = self.notifier.take().unwrap_or_else(|| {
            let realm = self.realm();
            let notifier = object_notifier(realm, &self.obj); // Throws
            realm.coordinator().register_notifier(notifier.clone()); // Throws
            NotifierHandle::new(notifier)
        });
        self.notifier.insert(handle).notifier().add_callback(callback, key_paths) // Throws
    }
}
