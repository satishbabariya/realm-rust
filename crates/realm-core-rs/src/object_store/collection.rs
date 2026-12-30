//! Port of `object-store/collection.cpp`: what the object-store accessors [`List`], [`Set`] and
//! [`Dictionary`] have in common.
//!
//! These are ordinary Rust types. No C++ code uses them: the C API makes a handle that owns one, and
//! hands out only its address.
//!
//! `collection_rtti.s` has the vtable and typeinfo of `_Sp_counted_ptr_inplace<ListNotifier>`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ops::{Deref, DerefMut};

use super::list_notifier::list_notifier_ctor1 as list_notifier_ctor;
use super::object::{token_for_new_callback, NotifierHandle, OptKeyPathsRepr};
use super::object_schema::from_core_type_col;
use super::results::core_impl::construct_from_collection as construct_results;
use super::shared_realm::coordinator::notify::register_notifier;
use super::shared_realm::{
    audit_context, is_frozen, is_in_transaction, read_group, read_transaction_version, transaction,
    verify_notifications_available, verify_thread, VersionId, R_TR,
};
use crate::abi::array::vtable_fn;
use crate::collection::base::{CollectionBase, CollectionType};
use crate::cxx::operator_delete;
use crate::db::p_bytes;
use crate::error_codes::code;
use crate::group::Group;
use crate::lst::mixed::typed_link;
use crate::obj::{throw_logic_like, Obj};
use crate::path_element::PathElement;
use crate::query::inline::rd;
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::throw::{throw_format, Class};
use crate::transaction::import::import_copy_of_collection;
use crate::types::{data_type, Mixed, TableRef};

core::arch::global_asm!(include_str!("collection_rtti.s"), options(att_syntax));

/// `PropertyType`: the type of the elements is in the lower bits.
const PROPERTY_TYPE_OBJECT: u16 = 7;
const PROPERTY_TYPE_COMPARE_MASK: u16 = 0xfc3f;
const PROPERTY_TYPE_NOT_COLLECTION: u16 = 0xfc7f;

/// `sizeof(ListNotifier)`
const NOTIFIER_SIZE: usize = 0x258;
const NOTIFIER_BLOCK: usize = NOTIFIER_SIZE + 0x10;
const NOTIFIER_HAVE_CALLBACKS: usize = 0x208;
/// `AuditInterface::record_read`
const VS_AUDIT_RECORD_READ: usize = 0x18;

extern "C" {
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static VT_SP_NOTIFIER: [*const u8; 7];
}

/// `throw NotImplemented()`
#[cold]
pub(super) fn not_implemented() -> ! {
    use crate::exceptions::NotImplemented as E;
    let (vtable, type_info) = (E::VTABLE.as_ptr().cast(), E::TI.as_ptr().cast());
    // SAFETY: the parts are those of the class.
    unsafe { throw_logic_like(code::IllegalOperation, b"Not implemented", vtable, type_info, E::d1, false) }
}

/// What kind of accessor a [`Collection`] is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    List,
    Set,
    Dictionary,
}

impl Kind {
    /// `type_name()`
    const fn name(self) -> &'static [u8] {
        match self {
            Kind::List => b"List",
            Kind::Set => b"Set",
            Kind::Dictionary => b"Dictionary",
        }
    }

    const fn collection_type(self) -> CollectionType {
        match self {
            Kind::List => CollectionType::List,
            Kind::Set => CollectionType::Set,
            Kind::Dictionary => CollectionType::Dictionary,
        }
    }
}

/// `object_store::Collection`: an accessor for a list, a set or a dictionary of a `Realm`.
///
/// The fields are dropped in this order. The notifier is first, because it uses the others.
pub(crate) struct Collection {
    notifier: NotifierHandle,
    /// The [`CollectionBase`]. It is null if there was no object to make it for.
    core: SharedPtr,
    /// Null only if `core` is.
    realm: SharedPtr,
    /// The `PropertyType`, without the bits for the kind of collection.
    element_type: u16,
    /// Whether the elements are embedded objects.
    embedded: bool,
    kind: Kind,
}

/// One of the three accessors, which are a [`Collection`] with more methods.
pub(crate) trait Accessor: DerefMut<Target = Collection> {
    const KIND: Kind;
    fn from_collection(collection: Collection) -> Self;
}

macro_rules! accessor {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub(crate) struct $name(Collection);

        impl Deref for $name {
            type Target = Collection;
            fn deref(&self) -> &Collection {
                &self.0
            }
        }
        impl DerefMut for $name {
            fn deref_mut(&mut self) -> &mut Collection {
                &mut self.0
            }
        }
        impl Accessor for $name {
            const KIND: Kind = Kind::$name;
            fn from_collection(collection: Collection) -> Self {
                debug_assert!(collection.kind == Self::KIND);
                $name(collection)
            }
        }
    };
}
accessor!(
    /// `realm::List`
    List
);
accessor!(
    /// `object_store::Set`
    Set
);
accessor!(
    /// `object_store::Dictionary`
    Dictionary
);

/// The copy uses the same collection, but it has no notifier.
impl Clone for Collection {
    fn clone(&self) -> Self {
        Collection {
            notifier: NotifierHandle::null(),
            core: self.core.clone(),
            realm: self.realm.clone(),
            ..*self
        }
    }
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

impl Collection {
    const fn empty(kind: Kind) -> Self {
        Collection {
            notifier: NotifierHandle::null(),
            core: SharedPtr::null(),
            realm: SharedPtr::null(),
            element_type: 0,
            embedded: false,
            kind,
        }
    }

    /// An accessor for a collection whose object does not exist any more.
    pub(crate) fn detached<T: Accessor>() -> T {
        T::from_collection(Self::empty(T::KIND))
    }

    /// `Collection(realm, collection)`
    ///
    /// # Safety
    /// `realm` must be a live `Realm`, and `core` a [`CollectionBase`] of it.
    pub(crate) unsafe fn new<T: Accessor>(realm: SharedPtr, core: SharedPtr) -> T {
        let mut collection = Collection { core, realm, ..Self::empty(T::KIND) };
        collection.element_type = from_core_type_col(collection.core().col_key()) & PROPERTY_TYPE_NOT_COLLECTION;
        if collection.is_object() {
            let target = collection.target_table(); // Throws
            // SAFETY: the target of a link column is a table of the same realm.
            collection.embedded = unsafe { crate::table::Table::from_ref(&target) }.is_embedded(); // Throws
        }
        T::from_collection(collection)
    }

    /// `Collection(realm, obj, col)`
    ///
    /// # Safety
    /// `realm` must be a live `Realm`, and `obj` an object of it.
    pub(crate) unsafe fn of_object<T: Accessor>(realm: &SharedPtr, obj: &Obj, col: i64) -> T {
        // SAFETY: same contract.
        unsafe { Self::new(realm.clone(), obj.collection(col)) } // Throws
    }

    /// `freeze(frozen_realm)`: the same collection in another realm, or a detached one if the object
    /// is not there.
    ///
    /// # Safety
    /// `realm` must be a live `Realm`.
    pub(crate) unsafe fn freeze<T: Accessor>(this: &T, realm: &SharedPtr) -> T {
        // SAFETY: same contract. `import_copy_of_collection` writes a pointer to a collection of
        // that realm, or null.
        unsafe {
            let mut copy = core::mem::MaybeUninit::uninit();
            let tr = transaction(realm.get()); // Throws
            import_copy_of_collection(copy.as_mut_ptr(), tr, this.core().as_ptr()); // Throws
            let copy = copy.assume_init();
            if copy.get().is_null() {
                return Self::detached();
            }
            Self::new(realm.clone(), copy) // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Checks and accessors
// ---------------------------------------------------------------------------

impl Collection {
    /// The collection. Throws if the accessor is detached.
    pub(super) fn core(&self) -> &CollectionBase {
        if self.core.get().is_null() {
            self.throw_not_attached();
        }
        // SAFETY: `new` makes sure that this is a collection. The accessor keeps it alive.
        unsafe { CollectionBase::from_ptr(self.core.get()) }
    }

    /// The collection as `T`, one of the core classes. Throws if the collection is of another kind: a
    /// property for any value can have another kind of collection than the caller asked for.
    ///
    /// # Safety
    /// All collections of the kind of this accessor (and, for links, with such elements) must be a `T`.
    pub(super) unsafe fn core_as<T>(&self) -> &T {
        let core = self.core();
        let wanted = self.kind.collection_type();
        if core.collection_type() as u32 != wanted as u32 {
            wanted.throw_not_this();
        }
        // SAFETY: same contract. The core classes start with the `CollectionBase`.
        unsafe { &*core.as_ptr().cast() }
    }

    pub(super) fn core_ptr(&self) -> &SharedPtr {
        &self.core
    }

    pub(crate) const fn kind(&self) -> Kind {
        self.kind
    }

    pub(crate) fn realm(&self) -> &SharedPtr {
        &self.realm
    }

    pub(super) fn is_embedded(&self) -> bool {
        self.embedded
    }

    /// Whether the elements are links to objects of one table.
    pub(super) fn is_object(&self) -> bool {
        (self.element_type ^ PROPERTY_TYPE_OBJECT) & PROPERTY_TYPE_COMPARE_MASK == 0
    }

    /// The table that the links go to.
    pub(super) fn target_table(&self) -> TableRef {
        let core = self.core();
        core.obj().target_table(core.col_key()) // Throws
    }

    /// `is_valid()`: whether the object still exists, and the realm has a transaction.
    pub(crate) fn is_valid(&self) -> bool {
        if self.core.get().is_null() {
            return false;
        }
        // SAFETY: the realm is alive if there is a collection.
        unsafe {
            verify_thread(self.realm.get()); // Throws
            !rd::<*mut u8>(self.realm.get(), R_TR).is_null() && self.core().is_attached()
        }
    }

    pub(crate) fn verify_attached(&self) {
        if !self.is_valid() {
            self.throw_not_attached();
        }
    }

    pub(super) fn verify_in_transaction(&self) {
        self.verify_attached();
        // SAFETY: an attached accessor has a realm.
        if !unsafe { is_in_transaction(self.realm.get()) } {
            throw_format(
                Class::WrongTransactionState,
                code::WrongTransactionState,
                c"Cannot modify managed %1 outside of a write transaction.",
                &[p_bytes(self.kind.name())],
            );
        }
    }

    #[cold]
    fn throw_not_attached(&self) -> ! {
        let message = if self.core.get().is_null() {
            c"%1 was never initialized and is invalid."
        } else {
            c"%1 is no longer valid. Either the parent object was deleted or the containing Realm has been invalidated or closed."
        };
        throw_format(Class::LogicError, code::InvalidatedObject, message, &[p_bytes(self.kind.name())])
    }

    pub(crate) fn is_frozen(&self) -> bool {
        // SAFETY: the realm is alive if there is one.
        !self.realm.get().is_null() && unsafe { is_frozen(self.realm.get()) }
    }

    /// `get_parent_object_key()`
    pub(crate) fn parent_object_key(&self) -> i64 {
        self.verify_attached();
        self.core().owner_key()
    }

    /// `get_parent_column_key()`
    pub(crate) fn parent_column_key(&self) -> i64 {
        self.verify_attached();
        self.core().col_key()
    }

    /// `get_parent_table_key()`
    pub(crate) fn parent_table_key(&self) -> u32 {
        self.verify_attached();
        self.core().table().key()
    }

    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.verify_attached();
        self.core().len()
    }

    /// Whether both are of the same kind, for the same property of the same object of the same realm.
    pub(crate) fn is_same_as(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.realm.get() == other.realm.get()
            && self.parent_table_key() == other.parent_table_key()
            && self.parent_column_key() == other.parent_column_key()
            && self.parent_object_key() == other.parent_object_key()
    }

    /// `record_audit_read(obj)`
    pub(super) fn record_audit_read(&self, obj: &Obj) {
        type RecordRead = unsafe extern "C-unwind" fn(*mut u8, VersionId, *const Obj, *const Obj, i64);
        // SAFETY: the realm is alive. The slot of its audit context has this signature.
        unsafe {
            let audit = audit_context(self.realm.get());
            if audit.is_null() {
                return;
            }
            let version = read_transaction_version(self.realm.get()); // Throws
            let core = self.core();
            let record = vtable_fn::<RecordRead>(audit, VS_AUDIT_RECORD_READ);
            record(audit, version, obj, core.obj_ptr(), core.col_key()) // Throws
        }
    }

    /// `record_audit_read(value)`: for a link, a read of its target.
    pub(super) fn record_audit_read_of(&self, value: &Mixed) {
        // SAFETY: the realm is alive.
        unsafe {
            if value.is_type(data_type::TYPED_LINK) && !audit_context(self.realm.get()).is_null() {
                let group = Group::at(read_group(self.realm.get())); // Throws
                self.record_audit_read(&group.object(typed_link(value))); // Throws
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Nested collections
// ---------------------------------------------------------------------------

impl Collection {
    /// `insert_collection(element, type)`: at the element, which must be new.
    pub(crate) fn insert_collection(&self, element: &PathElement, kind: Kind) {
        self.verify_in_transaction();
        self.core().insert_collection(element, kind.collection_type()) // Throws
    }

    /// `set_collection(element, type)`: replaces the element.
    pub(crate) fn set_collection(&self, element: &PathElement, kind: Kind) {
        self.verify_in_transaction();
        self.core().set_collection(element, kind.collection_type()) // Throws
    }

    /// `get_list(element)` or `get_dictionary(element)`, for the kind of `T`.
    pub(crate) fn nested<T: Accessor>(&self, element: &PathElement) -> T {
        // SAFETY: the collection is one of this realm.
        unsafe { Self::nested_in(&self.realm, self.core(), element) } // Throws
    }

    /// The nested collection at this element of `parent`.
    ///
    /// # Safety
    /// `realm` must be a live `Realm`, and `parent` a collection of it.
    pub(super) unsafe fn nested_in<T: Accessor>(realm: &SharedPtr, parent: &CollectionBase, element: &PathElement) -> T {
        let core = match T::KIND {
            Kind::Dictionary => parent.dictionary_at(element), // Throws
            Kind::List => parent.list_at(element),             // Throws
            Kind::Set => unreachable!("a set is never an element"),
        };
        // SAFETY: same contract. The nested collection is one of the same realm.
        unsafe { Self::new(realm.clone(), core) } // Throws
    }
}

// ---------------------------------------------------------------------------
// Results and notifications
// ---------------------------------------------------------------------------

impl Collection {
    /// `as_results()`
    ///
    /// # Safety
    /// `results` must be memory for a `Results`.
    pub(crate) unsafe fn as_results(&self, results: *mut u8) {
        self.verify_attached();
        // SAFETY: same contract.
        unsafe { construct_results(results, self.realm.clone(), self.core.clone()) } // Throws
    }

    fn create_notifier(&mut self) {
        // SAFETY: the vtable is that of the block of a `ListNotifier`, which the function constructs.
        // The notifier is that of a live realm.
        unsafe {
            let notifier = InPlaceBlock::<[u64; NOTIFIER_SIZE / 8]>::make_shared((&raw const VT_SP_NOTIFIER).cast(), |this| {
                let mut realm = self.realm.clone();
                let core = self.core().as_ptr();
                list_notifier_ctor(this.cast(), realm.0.as_mut_ptr().cast(), core, self.element_type.into()) // Throws
            });
            self.notifier.set(notifier.clone());
            let mut argument = notifier;
            register_notifier((&raw mut argument).cast()); // Throws
        }
    }

    /// `add_notification_callback(callback, key_paths)`
    ///
    /// # Safety
    /// `token` must be memory for a `NotificationToken`. `callback` must point to a
    /// `CollectionChangeCallback`, and `key_paths` to an optional vector. Both are moved from.
    pub(crate) unsafe fn add_notification_callback(
        &mut self,
        token: *mut u8,
        callback: *mut SharedPtr,
        key_paths: *mut OptKeyPathsRepr,
    ) {
        self.verify_attached();
        // SAFETY: same contract. An attached accessor has a realm.
        unsafe {
            verify_notifications_available(self.realm.get(), 1); // Throws
            // Without callbacks the notifier can have missed changes, so there must be a new one.
            let notifier = self.notifier.get();
            if !notifier.is_null() && !rd::<bool>(notifier, NOTIFIER_HAVE_CALLBACKS) {
                self.notifier.reset();
            }
            if self.notifier.get().is_null() {
                self.create_notifier(); // Throws
            }
            token_for_new_callback(token, self.notifier.as_raw(), callback.cast(), key_paths); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// _Sp_counted_ptr_inplace<ListNotifier>
// ---------------------------------------------------------------------------

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sp_notifier_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_notifier_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sp_notifier_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, NOTIFIER_BLOCK);
    }
}
/// `_M_dispose()`: the notifier's virtual destructor (slot 0).
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_notifier_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = this.add(16);
        vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(obj, 0)(obj)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_notifier_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, NOTIFIER_BLOCK);
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `ti` is the exception's typeinfo.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_notifier_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
    }
}
