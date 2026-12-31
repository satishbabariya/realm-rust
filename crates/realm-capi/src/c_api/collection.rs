//! `realm_list_t`, `realm_set_t` and `realm_dictionary_t`: the handles that own an accessor, the
//! thread-safe references to them, and what their entry points have in common.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use super::handle::{AnyHandle, Content, Handle, OwnedHandle};
use super::handles::RealmHandle;
use super::wrap_err;
use crate::error::attempt;
use crate::error_codes::code;
use crate::object_store::collection::{Accessor, Collection};
use crate::object_store::thread_safe_reference::CollectionReference;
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

/// `realm_list_t`, `realm_set_t` or `realm_dictionary_t`
pub(crate) type CollectionHandle<T> = Handle<T>;

impl<T: Accessor + Clone + 'static> Content for T {
    fn clone_handle(&self) -> OwnedHandle {
        Handle::new(self.clone()).into()
    }

    fn is_frozen(&self) -> bool {
        Collection::is_frozen(self)
    }

    fn is_same_as(&self, other: AnyHandle) -> bool {
        other.get().is_some_and(|other: &T| Collection::is_same_as(self, other)) // Throws
    }

    fn reference(&self) -> OwnedHandle {
        Handle::new(CollectionReference::new(self)).into() // Throws
    }
}

// ---------------------------------------------------------------------------
// Thread-safe references
// ---------------------------------------------------------------------------

impl Content for CollectionReference {}

/// `throw LogicError{ErrorCodes::IllegalOperation, "Thread safe reference type mismatch"}`
#[cold]
pub(super) fn throw_tsr_mismatch() -> ! {
    throw(Class::LogicError, code::IllegalOperation, b"Thread safe reference type mismatch")
}

/// `realm_*_from_thread_safe_reference()`
pub(super) fn from_reference<T: Accessor + Content>(
    realm: &RealmHandle,
    reference: Option<AnyHandle>,
) -> Option<Box<CollectionHandle<T>>> {
    wrap_err(|| {
        let reference: Option<&CollectionReference> = reference.and_then(AnyHandle::get);
        let reference = reference.filter(|reference| reference.kind() == T::KIND).unwrap_or_else(|| throw_tsr_mismatch());
        let collection = reference.resolve(realm.database()); // Throws
        Some(CollectionHandle::new(collection))
    })
}

// ---------------------------------------------------------------------------
// What the entry points have in common
// ---------------------------------------------------------------------------

/// `try { f(); } catch (NoSuchTable&) {...} catch (KeyNotFound&) {...}`, as in every
/// `realm_*_resolve_in`: whether `f` threw one of these.
pub(super) fn catch_resolve_errors(f: impl FnOnce()) -> bool {
    let Err(error) = attempt(f) else { return false };
    if !error.is_a(Class::KeyNotFound) && !error.is_a(Class::NoSuchTable) {
        error.throw() // Throws
    }
    true
}

/// `realm_*_resolve_in()`: the collection in another realm, or null if it is not there.
pub(super) fn resolve_in<T: Accessor + Content>(
    from: &CollectionHandle<T>,
    realm: &RealmHandle,
    resolved: &mut MaybeUninit<Option<Box<CollectionHandle<T>>>>,
) -> bool {
    wrap_err(|| {
        let mut found = None;
        catch_resolve_errors(|| {
            let frozen = Collection::freeze(&from.value, realm.database()); // Throws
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
