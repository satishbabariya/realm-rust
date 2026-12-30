//! Port of `object-store/object.cpp`: [`Object`], the accessor for an object of a `Realm`, and what the
//! accessors have in common for their notifiers.
//!
//! `Object` is an ordinary Rust type. No C++ code uses it: the C API makes a handle that owns one, and
//! hands out only its address. The exceptions that `object.cpp` has classes for are `LogicError`s here,
//! because the C API only shows the code and the message of one.
//!
//! `object_rtti.s` has the vtable and typeinfo of `_Sp_counted_ptr_inplace<ObjectNotifier>`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::collection_notifications::notification_token_ctor;
use super::collection_notifier::{collection_notifier_add_callback, collection_notifier_unregister};
use super::object_notifier::object_notifier_ctor1 as object_notifier_ctor;
use super::schema::{schema_find_key_const, schema_find_name_const, OS_TABLE_KEY};
use super::shared_realm::coordinator::notify::register_notifier;
use super::shared_realm::{
    audit_context, is_frozen, read_group, read_transaction_version, transaction, verify_notifications_available,
    verify_thread,
};
use crate::abi::array::vtable_fn;
use crate::cxx::operator_delete;
use crate::db::{p_bytes, sp_add_ref, sp_release};
use crate::error_codes::code;
use crate::group::throw_no_such_table;
use crate::obj::Obj;
use crate::query::inline::rd;
use crate::serializer::s_bytes;
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::table::Table;
use crate::throw::{throw_format, Class};
use crate::transaction::group_get_table;
use crate::transaction::import::import_copy_of_obj;

pub(super) use super::shared_realm::VersionId;

core::arch::global_asm!(include_str!("object_rtti.s"), options(att_syntax));

/// `Realm::m_schema` (`Schema`, a `std::vector<ObjectSchema>`), and its end.
const REALM_SCHEMA: usize = 0x1b0;
const REALM_SCHEMA_END: usize = REALM_SCHEMA + 8;
/// `AuditInterface::record_read`
const VS_AUDIT_RECORD_READ: usize = 0x18;
/// `ColKey()` and `TableKey()`
const NULL_COL_KEY: i64 = i64::MAX;
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;

/// `sizeof(ObjectNotifier)`
const NOTIFIER_SIZE: usize = 0x248;
const NOTIFIER_BLOCK: usize = NOTIFIER_SIZE + 0x10;

extern "C" {
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static VT_SP_NOTIFIER: [*const u8; 7];
}

// ---------------------------------------------------------------------------
// Object
// ---------------------------------------------------------------------------

/// `realm::Object`: an accessor for an object of a `Realm`.
///
/// The fields are dropped in this order. The notifier is first, because it uses the others.
pub(crate) struct Object {
    notifier: NotifierHandle,
    /// Null only if there was no object to make the accessor for.
    realm: SharedPtr,
    obj: Obj,
    /// The key of the class, with which the realm has its `ObjectSchema`.
    class: u32,
}

/// The size that the callers of `_realm_object_from_native_copy()` have for it.
const _: () = assert!(size_of::<Object>() == 0x68);

/// The copy is for the same object, but it has no notifier.
impl Clone for Object {
    fn clone(&self) -> Self {
        Object {
            notifier: NotifierHandle::null(),
            realm: self.realm.clone(),
            obj: self.obj.clone(),
            class: self.class,
        }
    }
}

impl Object {
    /// `Object()`: an accessor for an object that does not exist any more.
    pub(crate) const fn detached() -> Self {
        Object { notifier: NotifierHandle::null(), realm: SharedPtr::null(), obj: Obj::null(), class: NULL_TABLE_KEY }
    }

    /// `Object(realm, obj)`
    ///
    /// # Safety
    /// `realm` must be a live `Realm`, and `obj` an object of it, or one without a table.
    pub(crate) unsafe fn new(realm: &SharedPtr, obj: Obj) -> Self {
        let class = if obj.truthy() { obj.table().key() } else { NULL_TABLE_KEY }; // Throws
        let object = Object { notifier: NotifierHandle::null(), realm: realm.clone(), obj, class };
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

    fn create_notifier(&mut self) {
        // SAFETY: the vtable is that of the block of an `ObjectNotifier`, which the function
        // constructs. The notifier is that of a live realm.
        unsafe {
            let notifier = InPlaceBlock::<[u64; NOTIFIER_SIZE / 8]>::make_shared((&raw const VT_SP_NOTIFIER).cast(), |this| {
                let mut realm = self.realm.clone();
                object_notifier_ctor(this.cast(), realm.0.as_mut_ptr().cast(), (&raw const self.obj).cast()) // Throws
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
        // SAFETY: same contract. An object that exists has a realm.
        unsafe {
            verify_notifications_available(self.realm.get(), 1); // Throws
            if self.notifier.get().is_null() {
                self.create_notifier(); // Throws
            }
            token_for_new_callback(token, self.notifier.as_raw(), callback.cast(), key_paths); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// shared_ptr / Handle helpers
// ---------------------------------------------------------------------------

/// Runs `f` if dropped while armed: cleanup of a partly built object while
/// an exception unwinds out of its constructor.
pub(super) struct OnUnwind<F: FnMut()>(pub(super) F);
impl<F: FnMut()> Drop for OnUnwind<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// `shared_ptr` copy construction into `dst` (`[ptr, ctrl]`).
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to a live `shared_ptr`.
pub(super) unsafe fn sp_copy(dst: *mut [usize; 2], src: *const [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *src;
        *dst = [p, c];
        if c != 0 {
            sp_add_ref(c as *mut u8);
        }
    }
}

/// `~shared_ptr()`.
///
/// # Safety
///
/// `sp` points to a live `shared_ptr`, not used again.
pub(super) unsafe fn sp_destroy(sp: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let c = (*sp)[1];
        if c != 0 {
            sp_release(c as *mut u8);
        }
    }
}

/// `shared_ptr::operator=(const shared_ptr&)`: the new control block gains a
/// reference before the old one loses its.
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to a live `shared_ptr`.
pub(super) unsafe fn sp_copy_assign(dst: *mut [usize; 2], src: *const [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *src;
        (*dst)[0] = p;
        let old = (*dst)[1];
        if c != old {
            if c != 0 {
                sp_add_ref(c as *mut u8);
            }
            if old != 0 {
                sp_release(old as *mut u8);
            }
            (*dst)[1] = c;
        }
    }
}

/// `shared_ptr::operator=(shared_ptr&&)`: take the source, then release the
/// old control block.
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to a live `shared_ptr`.
pub(super) unsafe fn sp_move_assign(dst: *mut [usize; 2], src: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *src;
        *src = [0, 0];
        let old = (*dst)[1];
        *dst = [p, c];
        if old != 0 {
            sp_release(old as *mut u8);
        }
    }
}

/// `Handle::reset()`: unregister the notifier, then drop the reference.
///
/// # Safety
///
/// `h` points to a live notifier `Handle`.
pub(super) unsafe fn handle_reset(h: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*h)[0] != 0 {
            collection_notifier_unregister((*h)[0] as *mut u8);
            let c = (*h)[1];
            *h = [0, 0];
            if c != 0 {
                sp_release(c as *mut u8);
            }
        }
    }
}

/// `CollectionNotifier::Handle<T>`: the notifier of an accessor. It is unregistered when dropped.
pub(super) struct NotifierHandle(SharedPtr);

impl NotifierHandle {
    pub(super) const fn null() -> Self {
        NotifierHandle(SharedPtr::null())
    }

    pub(super) fn get(&self) -> *mut u8 {
        self.0.get()
    }

    /// The handle as C++ has it.
    pub(super) fn as_raw(&mut self) -> *mut [usize; 2] {
        self.0 .0.as_mut_ptr().cast()
    }

    pub(super) fn reset(&mut self) {
        // SAFETY: the pointer is null or a notifier.
        unsafe { handle_reset(self.as_raw()) }
    }

    /// Replaces the notifier.
    ///
    /// # Safety
    /// `notifier` must be a `CollectionNotifier`.
    pub(super) unsafe fn set(&mut self, notifier: SharedPtr) {
        self.reset();
        self.0 = notifier;
    }
}

impl Drop for NotifierHandle {
    fn drop(&mut self) {
        self.reset();
    }
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// `std::optional<KeyPathArray>`: a vector of vectors and the engaged flag.
#[repr(C)]
pub(super) struct OptKeyPaths {
    begin: *mut [*mut u8; 3],
    end: *mut [*mut u8; 3],
    cap: *mut [*mut u8; 3],
    engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptKeyPaths>() == 32);

impl Drop for OptKeyPaths {
    fn drop(&mut self) {
        // SAFETY: when engaged, `begin..end` are the constructed key paths of
        // the owned buffer.
        unsafe {
            if !self.engaged {
                return;
            }
            self.engaged = false;
            let mut p = self.begin;
            while p != self.end {
                let [b, _, c] = *p;
                if !b.is_null() {
                    operator_delete(b, c as usize - b as usize);
                }
                p = p.add(1);
            }
            if !self.begin.is_null() {
                operator_delete(self.begin as *mut u8, self.cap as usize - self.begin as usize);
            }
        }
    }
}

/// A `shared_ptr` temporary that is released when dropped.
pub(super) struct SpTemp(pub(super) [usize; 2]);
impl Drop for SpTemp {
    fn drop(&mut self) {
        // SAFETY: the temporary owns this `shared_ptr`.
        unsafe { sp_destroy(&mut self.0) }
    }
}

/// `return {m_notifier, m_notifier->add_callback(std::move(callback), std::move(key_path_array))}`
/// for a notifier `Handle` (shared by `Object` and `Collection`): the
/// token's `shared_ptr` is copied first, then the arguments are moved into
/// temporaries (key paths, then callback).
///
/// # Safety
///
/// `ret` is writable storage for the result. `handle` points to a live notifier `Handle`. `callback` points to a live object of its C++ type. `key_paths` points to a live object of its C++ type.
pub(super) unsafe fn token_for_new_callback(
    ret: *mut u8,
    handle: *mut [usize; 2],
    callback: *mut [usize; 2],
    key_paths: *mut OptKeyPathsRepr,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let notifier = (*handle)[0] as *mut u8;
        let mut token_sp = SpTemp([0, 0]);
        sp_copy(&mut token_sp.0, handle);
        let mut kp = OptKeyPaths { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut(), engaged: false };
        if (*key_paths).engaged {
            kp.begin = (*key_paths).words[0] as *mut _;
            kp.end = (*key_paths).words[1] as *mut _;
            kp.cap = (*key_paths).words[2] as *mut _;
            (*key_paths).words = [0; 3];
            kp.engaged = true;
        }
        let mut cb = SpTemp(*callback);
        *callback = [0, 0];
        let token = collection_notifier_add_callback(notifier, cb.0.as_mut_ptr() as *mut u8, &mut kp as *mut OptKeyPaths as *mut u8);
        notification_token_ctor(ret, (&raw mut token_sp.0).cast(), token);
        drop(cb);
        drop(kp);
        drop(token_sp);
        ret
    }
}

/// The caller's `std::optional<KeyPathArray>` argument.
#[repr(C)]
pub struct OptKeyPathsRepr {
    pub(crate) words: [usize; 3],
    pub(crate) engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptKeyPathsRepr>() == 32);

// ---------------------------------------------------------------------------
// _Sp_counted_ptr_inplace<ObjectNotifier>
// ---------------------------------------------------------------------------

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sp_notifier_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_notifier_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to the notifier control block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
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
/// `this` points to the notifier control block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_notifier_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = this.add(16);
        let vt = *(obj as *const *const unsafe extern "C-unwind" fn(*mut u8));
        (*vt)(obj)
    }
}
/// # Safety
///
/// `this` points to the notifier control block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_notifier_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, NOTIFIER_BLOCK);
    }
}
/// # Safety
///
/// `this` points to the notifier control block. `ti` points to a live `std::type_info`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_notifier_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
    }
}
