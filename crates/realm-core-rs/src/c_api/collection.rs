//! `realm_list_t`, `realm_set_t` and `realm_dictionary_t`: the handles that own an accessor, the
//! thread-safe references to them, and what their entry points have in common.
//!
//! A caller only has the address of a handle. `realm_release()` and the other functions for all
//! kinds of handles call its virtual functions, so it starts with a vptr as the C++ class did.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;
use core::ptr::null;

use super::handles::{
    realm_rs_h_wrapc_clone, realm_rs_h_wrapc_equals, realm_rs_h_wrapc_get_tsr, realm_rs_h_wrapc_is_frozen,
    RealmHandle, WrapC, TI_TSR, TI_WRAPC, WRAPC_COOKIE,
};
use super::wrap_err;
use crate::abi::vtable::{address_point, si_class_type_info, Slot};
use crate::catch::{catch, catchable};
use crate::error_codes::code;
use crate::object_store::collection::{Accessor, Collection, Kind};
use crate::object_store::thread_safe_reference::ThreadSafeReference;
use crate::throw::{throw, Class};

/// Writes a result to an optional output argument.
pub(super) fn put<T>(out: Option<&mut MaybeUninit<T>>, value: T) {
    if let Some(out) = out {
        out.write(value);
    }
}

// ---------------------------------------------------------------------------
// The handles
// ---------------------------------------------------------------------------

/// `realm_list_t`, `realm_set_t` or `realm_dictionary_t`. `T` is [`Collection`] itself in the virtual
/// functions, which all three have in common. The accessors have the same representation.
#[repr(C)]
pub(crate) struct CollectionHandle<T> {
    base: WrapC,
    pub(super) value: T,
}

static HANDLE_TYPE_INFO: [Slot; 3] = si_class_type_info(b"16realm_collection\0", &raw const TI_WRAPC);
static HANDLE_VTABLE: [Slot; 8] = [
    Slot::new(null()),
    Slot::new((&raw const HANDLE_TYPE_INFO).cast()),
    Slot::new(handle_drop as *const u8),
    Slot::new(handle_delete as *const u8),
    Slot::new(handle_clone as *const u8),
    Slot::new(handle_is_frozen as *const u8),
    Slot::new(handle_equals as *const u8),
    Slot::new(handle_reference as *const u8),
];

impl<T: Accessor> CollectionHandle<T> {
    pub(super) fn new(value: T) -> Box<Self> {
        Box::new(CollectionHandle { base: WrapC { vptr: address_point(&HANDLE_VTABLE), cookie: WRAPC_COOKIE }, value })
    }
}

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a handle, which is not used again.
unsafe extern "C-unwind" fn handle_drop(this: *mut CollectionHandle<Collection>) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

extern "C-unwind" fn handle_delete(this: Box<CollectionHandle<Collection>>) {
    drop(this);
}

extern "C-unwind" fn handle_clone(this: &CollectionHandle<Collection>) -> Box<CollectionHandle<Collection>> {
    Box::new(CollectionHandle { base: WrapC { ..this.base }, value: this.value.clone() })
}

extern "C-unwind" fn handle_is_frozen(this: &CollectionHandle<Collection>) -> bool {
    this.value.is_frozen()
}

extern "C-unwind" fn handle_equals(this: &CollectionHandle<Collection>, other: &WrapC) -> bool {
    if other.vptr != this.base.vptr {
        return false;
    }
    // SAFETY: only these handles have this vptr.
    let other = unsafe { &*(&raw const *other).cast::<CollectionHandle<Collection>>() };
    this.value.is_same_as(&other.value) // Throws
}

extern "C-unwind" fn handle_reference(this: &CollectionHandle<Collection>) -> Box<CollectionReference> {
    let reference = ThreadSafeReference::of_collection(&this.value); // Throws
    let base = WrapC { vptr: address_point(&REFERENCE_VTABLE), cookie: WRAPC_COOKIE };
    Box::new(CollectionReference { base, reference, kind: this.value.kind() })
}

// ---------------------------------------------------------------------------
// Thread-safe references
// ---------------------------------------------------------------------------

/// The `realm_thread_safe_reference_t` of a collection.
#[repr(C)]
struct CollectionReference {
    base: WrapC,
    reference: ThreadSafeReference,
    kind: Kind,
}

static REFERENCE_TYPE_INFO: [Slot; 3] = si_class_type_info(b"26realm_collection_reference\0", &raw const TI_TSR);
static REFERENCE_VTABLE: [Slot; 8] = [
    Slot::new(null()),
    Slot::new((&raw const REFERENCE_TYPE_INFO).cast()),
    Slot::new(reference_drop as *const u8),
    Slot::new(reference_delete as *const u8),
    Slot::new(realm_rs_h_wrapc_clone as *const u8),
    Slot::new(realm_rs_h_wrapc_is_frozen as *const u8),
    Slot::new(realm_rs_h_wrapc_equals as *const u8),
    Slot::new(realm_rs_h_wrapc_get_tsr as *const u8),
];

/// The destructor that keeps the memory.
///
/// # Safety
/// `this` must be a reference, which is not used again.
unsafe extern "C-unwind" fn reference_drop(this: *mut CollectionReference) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}

extern "C-unwind" fn reference_delete(this: Box<CollectionReference>) {
    drop(this);
}

/// `throw LogicError{ErrorCodes::IllegalOperation, "Thread safe reference type mismatch"}`
#[cold]
pub(super) fn throw_tsr_mismatch() -> ! {
    throw(Class::LogicError, code::IllegalOperation, b"Thread safe reference type mismatch")
}

/// `realm_*_from_thread_safe_reference()`
pub(super) fn from_reference<T: Accessor>(
    realm: &RealmHandle,
    reference: Option<&WrapC>,
) -> Option<Box<CollectionHandle<T>>> {
    wrap_err(|| {
        let of_collection = |reference: &&WrapC| reference.vptr == address_point(&REFERENCE_VTABLE);
        let Some(reference) = reference.filter(of_collection) else { throw_tsr_mismatch() };
        // SAFETY: only these references have this vptr.
        let reference = unsafe { &*(&raw const *reference).cast::<CollectionReference>() };
        if reference.kind != T::KIND {
            throw_tsr_mismatch();
        }
        // SAFETY: the reference is one to this kind of collection. The realm of a handle is alive.
        let collection = unsafe { reference.reference.resolve_collection(realm.shared()) }; // Throws
        Some(CollectionHandle::new(collection))
    })
}

// ---------------------------------------------------------------------------
// What the entry points have in common
// ---------------------------------------------------------------------------

catchable! {
    /// `realm::NoSuchTable`
    struct NoSuchTable => realm_rs_capi_catch_no_such_table, "_ZTIN5realm11NoSuchTableE"
}
catchable! {
    /// `realm::KeyNotFound`
    struct KeyNotFound => realm_rs_capi_catch_key_not_found, "_ZTIN5realm11KeyNotFoundE"
}

/// `try { f(); } catch (NoSuchTable&) {...} catch (KeyNotFound&) {...}`, as in every
/// `realm_*_resolve_in`: whether `f` threw one of these.
pub(super) fn catch_resolve_errors(f: impl FnOnce()) -> bool {
    let mut no_table = false;
    let no_key = catch::<KeyNotFound>(|| no_table = catch::<NoSuchTable>(f, |_| ()), |_| ());
    no_key || no_table
}

/// `realm_*_resolve_in()`: the collection in another realm, or null if it is not there.
pub(super) fn resolve_in<T: Accessor>(
    from: &CollectionHandle<T>,
    realm: &RealmHandle,
    resolved: &mut MaybeUninit<Option<Box<CollectionHandle<T>>>>,
) -> bool {
    wrap_err(|| {
        let mut found = None;
        catch_resolve_errors(|| {
            // SAFETY: the realm of a handle is alive.
            let frozen = unsafe { Collection::freeze(&from.value, realm.shared()) }; // Throws
            if frozen.is_valid() {
                found = Some(CollectionHandle::new(frozen));
            }
        });
        resolved.write(found);
        true
    })
}

/// `realm_*_size()`
pub(super) fn size(collection: &Collection, out_size: Option<&mut MaybeUninit<usize>>) -> bool {
    wrap_err(|| {
        put(out_size, collection.len()); // Throws
        true
    })
}
