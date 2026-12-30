//! RAII helpers for C++ objects that Rust code creates and hands back to C++.
//!
//! An [`Error`](crate::error::Error) can unwind through any frame. The C++ compiler would have destroyed that
//! frame's automatic objects on the way out; these guards do the same.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::libstdcxx::StdString;
use crate::throw::throw_bad_alloc;

/// A C++ object constructed in place in a Rust stack buffer, destroyed exactly
/// once when the guard goes out of scope, including while an error
/// unwinds through this frame. Guards drop in reverse declaration order, as C++
/// automatic objects are destroyed. The buffer is never moved after
/// construction: the guard is only ever used through `ptr()` in the frame that
/// declared it.
pub(crate) struct CxxObj<const WORDS: usize> {
    buf: [u64; WORDS],
    dtor: Option<unsafe fn(*mut u8)>,
}

impl<const WORDS: usize> CxxObj<WORDS> {
    pub(crate) const fn new() -> Self {
        CxxObj { buf: [0; WORDS], dtor: None }
    }

    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }

    /// Destroy the object now, in place. Never use `drop(guard)` for this:
    /// that moves the buffer first, and a self-referencing object such as a
    /// short `std::string` would then be destroyed at the wrong address.
    pub(crate) fn destroy(&mut self) {
        if let Some(d) = self.dtor.take() {
            // SAFETY: the object is constructed, and `take` lets this happen once.
            unsafe { d(self.buf.as_mut_ptr().cast()) }
        }
    }

    /// Arm the guard once the object's constructor has returned.
    pub(crate) fn constructed(&mut self, dtor: unsafe fn(*mut u8)) {
        self.dtor = Some(dtor);
    }
}

impl<const WORDS: usize> Drop for CxxObj<WORDS> {
    fn drop(&mut self) {
        self.destroy()
    }
}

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

/// A `std::string` in a guard (libstdc++: 32 bytes).
pub(crate) type StdStringObj = CxxObj<{ crate::abi::layout::StdString_SIZE / 8 }>;

impl StdStringObj {
    /// Lets `build` construct the string, and destroys it when the guard is dropped.
    ///
    /// # Safety
    /// `build` must construct a `std::string` at its argument. The guard must stay in
    /// place after this call.
    pub(crate) unsafe fn construct(&mut self, build: impl FnOnce(*mut u8)) {
        build(self.ptr()); // Throws
        // SAFETY: the string is constructed, and the guard does this once.
        self.constructed(|string| unsafe { StdString::destroy(string.cast()) });
    }

    /// The string. Panics if there is none.
    pub(crate) fn string(&mut self) -> &mut StdString {
        assert!(self.dtor.is_some());
        // SAFETY: the guard has a constructed string, which did not move.
        unsafe { &mut *self.ptr().cast() }
    }
}

/// Runs `f` with a local `std::string` that is a copy of `bytes`.
pub(crate) fn with_string<R>(bytes: &[u8], f: impl FnOnce(&mut StdString) -> R) -> R {
    let mut string = StdStringObj::new();
    // SAFETY: the guard has room for the string, and stays in place.
    unsafe { string.construct(|string| StdString::construct_from(string.cast(), bytes)) }; // Throws
    let result = f(string.string()); // Throws
    string.destroy();
    result
}

extern "C" {
    /// `operator new(size, std::nothrow)`: null if there is not enough memory.
    #[link_name = "_ZnwmRKSt9nothrow_t"]
    fn operator_new_nothrow(size: usize, tag: &u8) -> *mut u8;
    #[link_name = "_ZnamRKSt9nothrow_t"]
    fn operator_new_array_nothrow(size: usize, tag: &u8) -> *mut u8;
}

/// `operator new(size)`
///
/// # Safety
/// The memory must be freed with [`operator_delete`].
pub(crate) unsafe fn operator_new(size: usize) -> *mut u8 {
    // SAFETY: any size is valid. The tag is an object with no content.
    check_memory(unsafe { operator_new_nothrow(size, &0) }) // Throws
}

fn check_memory(memory: *mut u8) -> *mut u8 {
    if memory.is_null() {
        throw_bad_alloc()
    }
    memory
}

/// `operator new[](size)`
///
/// # Safety
/// The memory must be freed with `operator delete[]`.
pub(crate) unsafe fn operator_new_array(size: usize) -> *mut u8 {
    // SAFETY: as in `operator_new`.
    check_memory(unsafe { operator_new_array_nothrow(size, &0) }) // Throws
}

extern "C" {
    /// Sized `operator delete(void*, size_t)`.
    #[link_name = "_ZdlPvm"]
    pub(crate) fn operator_delete(p: *mut u8, n: usize);
}
