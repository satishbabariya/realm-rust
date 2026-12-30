//! What the user of the C API has for an object of the crate: the address of a [`Handle`].
//!
//! The functions of `realm.h` for one kind of handle get a `&Handle<T>`. Those for all kinds, such as `realm_release()`,
//! get an [`AnyHandle`] or an [`OwnedHandle`]. They find the functions for the value with the header of the handle.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::any::Any;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use crate::error_codes::code;
use crate::throw::{throw, Class};

/// What a [`Handle`] can have, with what the functions for all kinds of handles do.
pub(crate) trait Content: Any {
    /// For `realm_clone()`
    fn clone_handle(&self) -> OwnedHandle {
        throw(Class::NotCloneable, code::NotCloneable, b"Not clonable")
    }

    /// For `realm_is_frozen()`
    fn is_frozen(&self) -> bool {
        false
    }

    /// For `realm_equals()`, if the handles are not the same.
    fn is_same_as(&self, _other: AnyHandle) -> bool {
        false
    }

    /// For `realm_create_thread_safe_reference()`
    fn reference(&self) -> OwnedHandle {
        let message = b"Thread safe references cannot be created for this object type";
        throw(Class::LogicError, code::IllegalOperation, message)
    }
}

#[repr(C)]
struct Header {
    content: unsafe fn(NonNull<Header>) -> NonNull<dyn Content>,
    delete: unsafe fn(NonNull<Header>),
}

#[repr(C)]
pub(crate) struct Handle<T> {
    header: Header,
    pub(super) value: T,
}

impl<T: Content> Handle<T> {
    pub(super) fn new(value: T) -> Box<Self> {
        Box::new(Self::on_stack(value))
    }

    /// A handle that the user can have for the time of a call. It must not be released.
    pub(super) fn on_stack(value: T) -> Self {
        Handle { header: Header { content: content_of::<T>, delete: delete::<T> }, value }
    }
}

impl<T> Deref for Handle<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Handle<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

/// # Safety
/// `handle` must be a `Handle<T>`.
unsafe fn content_of<T: Content>(handle: NonNull<Header>) -> NonNull<dyn Content> {
    let handle: *mut Handle<T> = handle.cast().as_ptr();
    // SAFETY: same contract. This is the address of a field, which is not null.
    unsafe { NonNull::new_unchecked(&raw mut (*handle).value) }
}

/// # Safety
/// `handle` must be a `Handle<T>` in a box, which is not used again.
unsafe fn delete<T: Content>(handle: NonNull<Header>) {
    // SAFETY: same contract.
    drop(unsafe { Box::from_raw(handle.cast::<Handle<T>>().as_ptr()) });
}

/// A handle of any kind that the user has.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct AnyHandle<'a>(NonNull<Header>, PhantomData<&'a ()>);

impl<'a> AnyHandle<'a> {
    pub(super) fn content(self) -> &'a dyn Content {
        // SAFETY: this is a handle, whose header has the function for its kind.
        unsafe { (self.0.as_ref().content)(self.0).as_ref() }
    }

    /// What the handle has, if that is a `T`.
    pub(super) fn get<T: Content>(self) -> Option<&'a T> {
        let content: &dyn Any = self.content();
        content.downcast_ref()
    }

    pub(super) fn is(self, other: AnyHandle) -> bool {
        self.0 == other.0
    }
}

/// A handle of any kind, which is deleted when this is dropped.
#[repr(transparent)]
pub(crate) struct OwnedHandle(NonNull<Header>);

impl<T: Content> From<Box<Handle<T>>> for OwnedHandle {
    fn from(handle: Box<Handle<T>>) -> Self {
        OwnedHandle(NonNull::from(Box::leak(handle)).cast())
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this owns the handle, whose header has the function for its kind.
        unsafe { (self.0.as_ref().delete)(self.0) } // Throws
    }
}
