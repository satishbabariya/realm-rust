//! Guards that run clean-up code when they are dropped.
//!
//! An [`Error`](crate::error::Error) can unwind through any frame. The C++ compiler would have destroyed that
//! frame's automatic objects on the way out; these guards do the same.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

/// Destroys a `T` at an address when it is dropped: a member that is constructed already when the
/// constructor of a later one throws.
pub(crate) struct OnUnwind<T> {
    this: *mut T,
    destroy: unsafe fn(*mut T),
}

impl<T> OnUnwind<T> {
    /// # Safety
    /// `this` must be constructed and stay in place while this exists, and `destroy` be the
    /// destructor for it.
    pub(crate) unsafe fn new(this: *mut T, destroy: unsafe fn(*mut T)) -> Self {
        OnUnwind { this, destroy }
    }

    /// Nothing is to be destroyed.
    pub(crate) fn disarm(self) {
        core::mem::forget(self);
    }
}

impl<T> Drop for OnUnwind<T> {
    fn drop(&mut self) {
        // SAFETY: the contract of `new`, and this happens once.
        unsafe { (self.destroy)(self.this) }
    }
}

/// Runs a function when it is dropped, unless it is cancelled.
pub(crate) struct OnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> OnDrop<F> {
    pub(crate) fn new(f: F) -> Self {
        OnDrop(Some(f))
    }

    /// The function will not run.
    pub(crate) fn cancel(mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

/// Runs `f` with a local `T` that never moves, and then destroys that.
///
/// # Safety
/// `construct` must construct a `T` at its argument, and `destroy` must be the destructor for it.
pub(crate) unsafe fn with_object<T, R>(
    construct: impl FnOnce(*mut T),
    destroy: unsafe fn(*mut T),
    f: impl FnOnce(&T) -> R,
) -> R {
    // SAFETY: same contract.
    unsafe { with_object_mut(construct, destroy, |object| f(object)) } // Throws
}

/// As [`with_object`], for an `f` that changes the object.
///
/// # Safety
/// As for [`with_object`].
pub(crate) unsafe fn with_object_mut<T, R>(
    construct: impl FnOnce(*mut T),
    destroy: unsafe fn(*mut T),
    f: impl FnOnce(&mut T) -> R,
) -> R {
    let mut object = core::mem::MaybeUninit::<T>::uninit();
    construct(object.as_mut_ptr()); // Throws
    // SAFETY: same contract. The guard destroys the object after this.
    unsafe {
        let object = OnUnwind::new(object.as_mut_ptr(), destroy);
        f(&mut *object.this) // Throws
    }
}
