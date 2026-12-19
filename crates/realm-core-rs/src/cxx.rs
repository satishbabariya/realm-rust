//! RAII helpers for C++ objects that Rust code creates and hands back to C++.
//!
//! Since the crate unwinds (see `panic_abort.rs`), a C++ exception can pass
//! through any Rust frame that calls C++. The C++ compiler would have destroyed
//! that frame's automatic objects and freed a half-built exception on the way
//! out; these guards do the same.

extern "C" {
    fn __cxa_allocate_exception(size: usize) -> *mut u8;
    fn __cxa_free_exception(p: *mut u8);
}
extern "C-unwind" {
    fn __cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}

/// Storage from `__cxa_allocate_exception` that is not yet thrown. As in a C++
/// throw expression, it is released with `__cxa_free_exception` if building the
/// exception object throws, and is owned by the runtime once thrown.
pub(crate) struct PendingException(*mut u8);

impl PendingException {
    pub(crate) unsafe fn new(size: usize) -> Self {
        PendingException(__cxa_allocate_exception(size))
    }

    pub(crate) fn ptr(&self) -> *mut u8 {
        self.0
    }

    /// `__cxa_throw` the constructed object; ownership passes to the runtime.
    pub(crate) unsafe fn throw(self, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> ! {
        let p = self.0;
        core::mem::forget(self);
        __cxa_throw(p, tinfo, dtor)
    }
}

impl Drop for PendingException {
    fn drop(&mut self) {
        unsafe { __cxa_free_exception(self.0) }
    }
}

/// A C++ object constructed in place in a Rust stack buffer, destroyed exactly
/// once when the guard goes out of scope, including while a C++ exception
/// unwinds through this frame. Guards drop in reverse declaration order, as C++
/// automatic objects are destroyed. The buffer is never moved after
/// construction: the guard is only ever used through `ptr()` in the frame that
/// declared it.
pub(crate) struct CxxObj<const WORDS: usize> {
    buf: [u64; WORDS],
    dtor: Option<unsafe fn(*mut u8)>,
}

impl<const WORDS: usize> CxxObj<WORDS> {
    pub(crate) fn new() -> Self {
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

/// A `std::string` in a guard (libstdc++: 32 bytes).
pub(crate) type StdStringObj = CxxObj<{ crate::abi::layout::StdString_SIZE / 8 }>;
