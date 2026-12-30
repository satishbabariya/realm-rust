//! Port of `object-store/object.cpp`: [`Object`], the accessor for an object of a `Realm`.
//!
//! `Object` is an ordinary Rust type. No C++ code uses it: the C API makes a handle that owns one, and
//! hands out only its address. The exceptions that `object.cpp` has classes for are `LogicError`s here,
//! because the C API only shows the code and the message of one.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::collection_notifier::{Callback, NotificationToken, NotifierHandle, RealmRef};
use super::deep_change_checker::KeyPathArray;
use super::object_notifier::object_notifier;
use super::schema::{schema_find_key_const, schema_find_name_const, OS_TABLE_KEY};
use super::shared_realm::coordinator::notify::register_notifier;
use super::shared_realm::{
    audit_context, is_frozen, read_group, read_transaction_version, transaction, verify_notifications_available,
    verify_thread, R_COORD,
};
use crate::abi::array::vtable_fn;
use crate::db::p_bytes;
use crate::error_codes::code;
use crate::group::throw_no_such_table;
use crate::obj::Obj;
use crate::query::inline::rd;
use crate::serializer::s_bytes;
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::throw::{throw_format, Class};
use crate::transaction::group_get_table;
use crate::transaction::import::import_copy_of_obj;

pub(super) use super::shared_realm::VersionId;

/// `Realm::m_schema` (`Schema`, a `std::vector<ObjectSchema>`), and its end.
const REALM_SCHEMA: usize = 0x1b0;
const REALM_SCHEMA_END: usize = REALM_SCHEMA + 8;
/// `AuditInterface::record_read`
const VS_AUDIT_RECORD_READ: usize = 0x18;
/// `ColKey()` and `TableKey()`
const NULL_COL_KEY: i64 = i64::MAX;
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

// ---------------------------------------------------------------------------
// Object
// ---------------------------------------------------------------------------

/// `realm::Object`: an accessor for an object of a `Realm`.
///
/// The fields are dropped in this order. The notifier is first, because it uses the others.
pub(crate) struct Object {
    notifier: Option<NotifierHandle>,
    /// Null only if there was no object to make the accessor for.
    realm: SharedPtr,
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
        Object { notifier: None, realm: SharedPtr::null(), obj: Obj::null(), class: NULL_TABLE_KEY }
    }

    /// `Object(realm, obj)`
    ///
    /// # Safety
    /// `realm` must be a live `Realm`, and `obj` an object of it, or one without a table.
    pub(crate) unsafe fn new(realm: &SharedPtr, obj: Obj) -> Self {
        let class = if obj.truthy() { obj.table().key() } else { NULL_TABLE_KEY }; // Throws
        let object = Object { notifier: None, realm: realm.clone(), obj, class };
        object.record_audit_read(); // Throws
        object
    }

    /// `Object(realm, class_name, key)`. Throws if there is no such object.
    ///
    /// # Safety
    /// `realm` must be a live `Realm`.
    pub(crate) unsafe fn of_class(realm: &SharedPtr, class_name: &[u8], key: i64) -> Self {
        // SAFETY: same contract. The schema and the group are those of the realm.
        unsafe {
            let schema = realm.get().add(REALM_SCHEMA);
            let class = schema_find_name_const(schema, class_name.as_ptr(), class_name.len());
            if class == rd(realm.get(), REALM_SCHEMA_END) {
                throw_no_such_table();
            }
            let table = group_get_table(read_group(realm.get()), rd(class, OS_TABLE_KEY)); // Throws
            Self::new(realm, Table::from_ref(&table).clusters.get(key)) // Throws
        }
    }

    /// `freeze(frozen_realm)`: the same object in another realm, or an object without a table if it is
    /// not there.
    ///
    /// # Safety
    /// `realm` must be a live `Realm`.
    pub(crate) unsafe fn freeze(&self, realm: &SharedPtr) -> Self {
        let mut copy = Obj::null();
        // SAFETY: same contract.
        unsafe {
            import_copy_of_obj(&mut copy, transaction(realm.get()), &self.obj); // Throws
            Self::new(realm, copy) // Throws
        }
    }

    /// `audit->record_read(version, obj, Obj(), ColKey())`
    fn record_audit_read(&self) {
        type RecordRead = unsafe extern "C-unwind" fn(*mut u8, VersionId, *const Obj, *const Obj, i64);
        // SAFETY: the realm is alive. The slot of its audit context has this signature.
        unsafe {
            let audit = audit_context(self.realm.get());
            if !audit.is_null() {
                let version = read_transaction_version(self.realm.get()); // Throws
                let record = vtable_fn::<RecordRead>(audit, VS_AUDIT_RECORD_READ);
                record(audit, version, &self.obj, &Obj::null(), NULL_COL_KEY) // Throws
            }
        }
    }

    pub(crate) fn realm(&self) -> &SharedPtr {
        &self.realm
    }

    pub(crate) fn obj(&self) -> &Obj {
        &self.obj
    }

    /// `get_object_schema()`: the class in the schema of the realm, if it is there.
    pub(crate) fn schema(&self) -> Option<*const u8> {
        if self.realm.get().is_null() {
            return None;
        }
        // SAFETY: the realm is alive, and the schema is a vector in it.
        unsafe {
            let class = schema_find_key_const(self.realm.get().add(REALM_SCHEMA), self.class);
            (class != rd(self.realm.get(), REALM_SCHEMA_END)).then_some(class)
        }
    }

    /// The name of the class. It is empty if the schema does not have the class.
    pub(crate) fn class_name(&self) -> &[u8] {
        // SAFETY: an `ObjectSchema` starts with its name.
        self.schema().map_or(&[], |class| unsafe { s_bytes(class) })
    }

    pub(crate) fn is_frozen(&self) -> bool {
        // SAFETY: the realm is alive if there is one.
        !self.realm.get().is_null() && unsafe { is_frozen(self.realm.get()) }
    }

    /// Whether the object still exists.
    pub(crate) fn is_valid(&self) -> bool {
        self.obj.is_valid()
    }

    /// `verify_attached()`: throws if the object does not exist any more.
    pub(crate) fn verify_attached(&self) {
        if !self.realm.get().is_null() {
            // SAFETY: the realm is alive.
            unsafe { verify_thread(self.realm.get()) }; // Throws
        }
        if !self.is_valid() {
            throw_format(
                Class::LogicError,
                code::InvalidatedObject,
                c"Accessing object of type %1 which has been invalidated or deleted",
                &[p_bytes(self.class_name())],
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
        // SAFETY: an object that exists has a realm, which is not closed.
        unsafe { verify_notifications_available(self.realm.get(), 1) }; // Throws
        // SAFETY: as above, and such a realm has a coordinator.
        let handle = self.notifier.take().unwrap_or_else(|| unsafe {
            let notifier = object_notifier(&RealmRef::new(self.realm.clone()), &self.obj); // Throws
            register_notifier(rd(self.realm.get(), R_COORD), notifier.clone()); // Throws
            NotifierHandle::new(notifier)
        });
        self.notifier.insert(handle).notifier().add_callback(callback, key_paths) // Throws
    }
}
