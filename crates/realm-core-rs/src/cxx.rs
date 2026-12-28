//! RAII helpers for C++ objects that Rust code creates and hands back to C++.
//!
//! Since the crate unwinds (see `panic_abort.rs`), a C++ exception can pass
//! through any Rust frame that calls C++. The C++ compiler would have destroyed
//! that frame's automatic objects and freed a half-built exception on the way
//! out; these guards do the same.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::libstdcxx::StdString;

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
    /// Storage for an exception object of `size` bytes. If there is no memory, this
    /// terminates.
    pub(crate) fn new(size: usize) -> Self {
        // SAFETY: any size is valid.
        PendingException(unsafe { __cxa_allocate_exception(size) })
    }

    pub(crate) fn ptr(&self) -> *mut u8 {
        self.0
    }

    /// `__cxa_throw` the constructed object; ownership passes to the runtime.
    ///
    /// # Safety
    /// The object must be constructed, and `tinfo` and `dtor` must be those of its
    /// class.
    pub(crate) unsafe fn throw(self, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> ! {
        let p = self.0;
        core::mem::forget(self);
        // SAFETY: same contract.
        unsafe { __cxa_throw(p, tinfo, dtor) }
    }
}

impl Drop for PendingException {
    fn drop(&mut self) {
        // SAFETY: the storage was not thrown, so it is still owned here.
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
        self.constructed(crate::unicode::std_string_dispose);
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

// `catch (...)` for Rust code.
//
// Rust cannot catch a C++ exception (`catch_unwind` aborts on a foreign
// exception), but a ported unit sometimes has to: `try { ... } catch (...) {}`
// swallows whatever the body throws. `realm_rs_try_catch_all(f, data)` is the
// function GCC 13 emits at -O2 for
//
//     extern "C" bool f(void (*f)(void*), void* d)
//     { try { f(d); return false; } catch (...) { return true; } }
//
// (with -fno-reorder-blocks-and-partition, so the landing pad stays in the
// same section): its LSDA has one catch-all clause around the call. Rust
// frames between it and the throw run their drops on the way, as for any
// unwind.
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl realm_rs_try_catch_all",
    ".hidden realm_rs_try_catch_all",
    ".type realm_rs_try_catch_all, @function",
    "realm_rs_try_catch_all:",
    ".Lrrtca_fb:",
    ".cfi_startproc",
    ".cfi_personality 0x9b, DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b, .Lrrtca_lsda",
    "endbr64",
    "movq %rdi, %rax",
    "subq $8, %rsp",
    ".cfi_def_cfa_offset 16",
    "movq %rsi, %rdi",
    ".Lrrtca_b0:",
    "call *%rax",
    ".Lrrtca_e0:",
    "xorl %eax, %eax",
    ".Lrrtca_ret:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Lrrtca_pad:",
    ".cfi_restore_state",
    "endbr64",
    "movq %rax, %rdi",
    "call __cxa_begin_catch@PLT",
    ".Lrrtca_b1:",
    "call __cxa_end_catch@PLT",
    ".Lrrtca_e1:",
    "movl $1, %eax",
    "jmp .Lrrtca_ret",
    ".cfi_endproc",
    ".size realm_rs_try_catch_all, .-realm_rs_try_catch_all",
    ".section .gcc_except_table,\"a\",@progbits",
    ".p2align 2",
    ".Lrrtca_lsda:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Lrrtca_tt-.Lrrtca_ttd",
    ".Lrrtca_ttd:",
    ".byte 0x1",
    ".uleb128 .Lrrtca_cse-.Lrrtca_csb",
    ".Lrrtca_csb:",
    ".uleb128 .Lrrtca_b0-.Lrrtca_fb",
    ".uleb128 .Lrrtca_e0-.Lrrtca_b0",
    ".uleb128 .Lrrtca_pad-.Lrrtca_fb",
    ".uleb128 0x1",
    ".uleb128 .Lrrtca_b1-.Lrrtca_fb",
    ".uleb128 .Lrrtca_e1-.Lrrtca_b1",
    ".uleb128 0",
    ".uleb128 0",
    ".Lrrtca_cse:",
    ".byte 0x1",
    ".byte 0",
    ".p2align 2",
    ".long 0",
    ".Lrrtca_tt:",
    ".hidden DW.ref.__gxx_personality_v0",
    ".weak DW.ref.__gxx_personality_v0",
    ".section .data.rel.local.DW.ref.__gxx_personality_v0,\"awG\",@progbits,DW.ref.__gxx_personality_v0,comdat",
    ".p2align 3",
    ".type DW.ref.__gxx_personality_v0, @object",
    ".size DW.ref.__gxx_personality_v0, 8",
    "DW.ref.__gxx_personality_v0:",
    ".quad __gxx_personality_v0",
    ".text",
    options(att_syntax)
);

extern "C-unwind" {
    fn realm_rs_try_catch_all(f: unsafe extern "C-unwind" fn(*mut u8), data: *mut u8) -> bool;
}

/// Calls the closure in `data`.
///
/// # Safety
/// `data` must point to an `Option<F>` that is not in use elsewhere.
unsafe extern "C-unwind" fn call_once<F: FnOnce()>(data: *mut u8) {
    // SAFETY: same contract.
    if let Some(f) = unsafe { &mut *data.cast::<Option<F>>() }.take() {
        f()
    }
}

/// `try { f(); } catch (...) {}` — returns `true` if a C++ exception was
/// caught (and discarded). A Rust panic still aborts (see `panic_abort.rs`).
pub(crate) fn try_catch_all<F: FnOnce()>(f: F) -> bool {
    let mut slot = Some(f);
    // SAFETY: `slot` is what `call_once` expects.
    unsafe { realm_rs_try_catch_all(call_once::<F>, (&raw mut slot).cast()) }
}

// `catch (const T&)` for Rust code, one helper per exception type `T`.
//
// `try_catch_type!(fn_name, "_ZTI...")` emits the function GCC 13 produces
// at -O2 for
//
//     extern "C" bool fn_name(void (*f)(void*), void* d)
//     { try { f(d); return false; } catch (const T&) { return true; } }
//
// The LSDA has one typed clause (type table entry: the typeinfo through a
// `DW.ref` slot); any other exception continues unwinding through
// `_Unwind_Resume`. The caught object is released before returning.
macro_rules! try_catch_type {
    ($name:ident, $ti:literal) => {
        core::arch::global_asm!(
            ".text",
            ".p2align 4",
            concat!(".globl ", stringify!($name)),
            concat!(".hidden ", stringify!($name)),
            concat!(".type ", stringify!($name), ", @function"),
            concat!(stringify!($name), ":"),
            concat!(".L", stringify!($name), "_fb:"),
            ".cfi_startproc",
            ".cfi_personality 0x9b, DW.ref.__gxx_personality_v0",
            concat!(".cfi_lsda 0x1b, .L", stringify!($name), "_lsda"),
            "endbr64",
            "movq %rdi, %rax",
            "subq $8, %rsp",
            ".cfi_def_cfa_offset 16",
            "movq %rsi, %rdi",
            concat!(".L", stringify!($name), "_b0:"),
            "call *%rax",
            concat!(".L", stringify!($name), "_e0:"),
            "xorl %eax, %eax",
            concat!(".L", stringify!($name), "_ret:"),
            "addq $8, %rsp",
            ".cfi_remember_state",
            ".cfi_def_cfa_offset 8",
            "ret",
            concat!(".L", stringify!($name), "_pad:"),
            ".cfi_restore_state",
            "endbr64",
            "subq $1, %rdx",
            "movq %rax, %rdi",
            concat!("jne .L", stringify!($name), "_resume"),
            "call __cxa_begin_catch@PLT",
            "call __cxa_end_catch@PLT",
            "movl $1, %eax",
            concat!("jmp .L", stringify!($name), "_ret"),
            concat!(".L", stringify!($name), "_resume:"),
            concat!(".L", stringify!($name), "_b1:"),
            "call _Unwind_Resume@PLT",
            concat!(".L", stringify!($name), "_e1:"),
            ".cfi_endproc",
            concat!(".size ", stringify!($name), ", .-", stringify!($name)),
            ".section .gcc_except_table,\"a\",@progbits",
            ".p2align 2",
            concat!(".L", stringify!($name), "_lsda:"),
            ".byte 0xff",
            ".byte 0x9b",
            concat!(".uleb128 .L", stringify!($name), "_tt-.L", stringify!($name), "_ttd"),
            concat!(".L", stringify!($name), "_ttd:"),
            ".byte 0x1",
            concat!(".uleb128 .L", stringify!($name), "_cse-.L", stringify!($name), "_csb"),
            concat!(".L", stringify!($name), "_csb:"),
            concat!(".uleb128 .L", stringify!($name), "_b0-.L", stringify!($name), "_fb"),
            concat!(".uleb128 .L", stringify!($name), "_e0-.L", stringify!($name), "_b0"),
            concat!(".uleb128 .L", stringify!($name), "_pad-.L", stringify!($name), "_fb"),
            ".uleb128 0x1",
            concat!(".uleb128 .L", stringify!($name), "_b1-.L", stringify!($name), "_fb"),
            concat!(".uleb128 .L", stringify!($name), "_e1-.L", stringify!($name), "_b1"),
            ".uleb128 0",
            ".uleb128 0",
            concat!(".L", stringify!($name), "_cse:"),
            ".byte 0x1",
            ".byte 0",
            ".p2align 2",
            concat!(".long DW.ref.", $ti, "-."),
            concat!(".L", stringify!($name), "_tt:"),
            concat!(".hidden DW.ref.", $ti),
            concat!(".weak DW.ref.", $ti),
            concat!(".section .data.rel.local.DW.ref.", $ti, ",\"awG\",@progbits,DW.ref.", $ti, ",comdat"),
            ".p2align 3",
            concat!(".type DW.ref.", $ti, ", @object"),
            concat!(".size DW.ref.", $ti, ", 8"),
            concat!("DW.ref.", $ti, ":"),
            concat!(".quad ", $ti),
            ".text",
            options(att_syntax)
        );
    };
}

pub(crate) use try_catch_type;

// `catch (T& e) { h(d, &e); }` for Rust code, where the handler runs inside
// the catch clause (it may rethrow with `__cxa_rethrow`, throw a new
// exception, or do work while the caught exception is still alive).
//
// `try_catch_with!(fn_name, "_ZTI..." [, "_ZTI..."])` emits
//
//     extern "C" bool fn_name(void (*f)(void*), void (*h)(void*, void*), void* d)
//     { try { f(d); return false; }
//       catch (T1& e) { h(d, &e); return true; }
//       [catch (T2& e) { h(d, &e); return true; }] }
//
// with the frame layout GCC 13 gives such a function. Both clauses call the
// same handler. If the handler throws, the landing pad ends the catch
// (`__cxa_end_catch`) and resumes unwinding. The type table refers to each
// typeinfo through a local slot, so the macro can be used for a type that
// other `global_asm!` blocks also catch.
macro_rules! try_catch_with {
    (@frame $name:ident, $types:expr, $actions:expr, $tt:expr) => {
        core::arch::global_asm!(
            ".text",
            ".p2align 4",
            concat!(".globl ", stringify!($name)),
            concat!(".hidden ", stringify!($name)),
            concat!(".type ", stringify!($name), ", @function"),
            concat!(stringify!($name), ":"),
            concat!(".L", stringify!($name), "_fb:"),
            ".cfi_startproc",
            ".cfi_personality 0x9b, DW.ref.__gxx_personality_v0",
            concat!(".cfi_lsda 0x1b, .L", stringify!($name), "_lsda"),
            "endbr64",
            "pushq %rbp",
            ".cfi_def_cfa_offset 16",
            ".cfi_offset 6, -16",
            "pushq %rbx",
            ".cfi_def_cfa_offset 24",
            ".cfi_offset 3, -24",
            "subq $8, %rsp",
            ".cfi_def_cfa_offset 32",
            "movq %rdi, %rax",
            "movq %rsi, %rbp",
            "movq %rdx, %rbx",
            "movq %rdx, %rdi",
            concat!(".L", stringify!($name), "_b0:"),
            "call *%rax",
            concat!(".L", stringify!($name), "_e0:"),
            "xorl %eax, %eax",
            concat!(".L", stringify!($name), "_ret:"),
            "addq $8, %rsp",
            ".cfi_remember_state",
            ".cfi_def_cfa_offset 24",
            "popq %rbx",
            ".cfi_def_cfa_offset 16",
            "popq %rbp",
            ".cfi_def_cfa_offset 8",
            "ret",
            concat!(".L", stringify!($name), "_pad:"),
            ".cfi_restore_state",
            "endbr64",
            "testq %rdx, %rdx",
            concat!("jle .L", stringify!($name), "_resume"),
            "movq %rax, %rdi",
            "call __cxa_begin_catch@PLT",
            "movq %rbx, %rdi",
            "movq %rax, %rsi",
            concat!(".L", stringify!($name), "_b1:"),
            "call *%rbp",
            concat!(".L", stringify!($name), "_e1:"),
            "call __cxa_end_catch@PLT",
            "movl $1, %eax",
            concat!("jmp .L", stringify!($name), "_ret"),
            concat!(".L", stringify!($name), "_pad2:"),
            "endbr64",
            "movq %rax, %rbx",
            "call __cxa_end_catch@PLT",
            "movq %rbx, %rdi",
            "call _Unwind_Resume@PLT",
            concat!(".L", stringify!($name), "_resume:"),
            "movq %rax, %rdi",
            "call _Unwind_Resume@PLT",
            concat!(".L", stringify!($name), "_end:"),
            ".cfi_endproc",
            concat!(".size ", stringify!($name), ", .-", stringify!($name)),
            ".section .gcc_except_table,\"a\",@progbits",
            ".p2align 2",
            concat!(".L", stringify!($name), "_lsda:"),
            ".byte 0xff",
            ".byte 0x9b",
            concat!(".uleb128 .L", stringify!($name), "_tt-.L", stringify!($name), "_ttd"),
            concat!(".L", stringify!($name), "_ttd:"),
            ".byte 0x1",
            concat!(".uleb128 .L", stringify!($name), "_cse-.L", stringify!($name), "_csb"),
            concat!(".L", stringify!($name), "_csb:"),
            // the body: both clauses (action record 1)
            concat!(".uleb128 .L", stringify!($name), "_b0-.L", stringify!($name), "_fb"),
            concat!(".uleb128 .L", stringify!($name), "_e0-.L", stringify!($name), "_b0"),
            concat!(".uleb128 .L", stringify!($name), "_pad-.L", stringify!($name), "_fb"),
            ".uleb128 0x1",
            // __cxa_begin_catch: no landing pad
            concat!(".uleb128 .L", stringify!($name), "_e0-.L", stringify!($name), "_fb"),
            concat!(".uleb128 .L", stringify!($name), "_b1-.L", stringify!($name), "_e0"),
            ".uleb128 0",
            ".uleb128 0",
            // the handler: end the catch, then resume (cleanup only)
            concat!(".uleb128 .L", stringify!($name), "_b1-.L", stringify!($name), "_fb"),
            concat!(".uleb128 .L", stringify!($name), "_e1-.L", stringify!($name), "_b1"),
            concat!(".uleb128 .L", stringify!($name), "_pad2-.L", stringify!($name), "_fb"),
            ".uleb128 0",
            // __cxa_end_catch and _Unwind_Resume: no landing pad
            concat!(".uleb128 .L", stringify!($name), "_e1-.L", stringify!($name), "_fb"),
            concat!(".uleb128 .L", stringify!($name), "_end-.L", stringify!($name), "_e1"),
            ".uleb128 0",
            ".uleb128 0",
            concat!(".L", stringify!($name), "_cse:"),
            $actions,
            ".p2align 2",
            $tt,
            concat!(".L", stringify!($name), "_tt:"),
            ".section .data.rel.local,\"aw\",@progbits",
            ".p2align 3",
            $types,
            ".text",
            options(att_syntax)
        );
    };
    ($name:ident, $ti:literal) => {
        crate::cxx::try_catch_with!(@frame $name,
            concat!(".L", stringify!($name), "_ti1: .quad ", $ti),
            // one action record: filter 1, end of list
            ".byte 0x1\n.byte 0",
            concat!(".long .L", stringify!($name), "_ti1-."));
    };
    ($name:ident, $ti1:literal, $ti2:literal) => {
        crate::cxx::try_catch_with!(@frame $name,
            concat!(".L", stringify!($name), "_ti1: .quad ", $ti1, "\n.L", stringify!($name), "_ti2: .quad ", $ti2),
            // record 1: filter 1, next is record 2 (one byte on); record 2: filter 2, end
            ".byte 0x1\n.byte 0x1\n.byte 0x2\n.byte 0",
            // filter n is the n-th entry counting back from the end of the table
            concat!(".long .L", stringify!($name), "_ti2-.\n.long .L", stringify!($name), "_ti1-."));
    };
}

pub(crate) use try_catch_with;

try_catch_type!(realm_rs_try_catch_invalid_argument, "_ZTIN5realm15InvalidArgumentE");

extern "C-unwind" {
    fn realm_rs_try_catch_invalid_argument(f: unsafe extern "C-unwind" fn(*mut u8), data: *mut u8) -> bool;
}

/// `try { f(); } catch (const InvalidArgument&) {}` — returns `true` if an
/// `InvalidArgument` (or a subclass) was caught; anything else propagates.
pub(crate) fn try_catch_invalid_argument<F: FnOnce()>(f: F) -> bool {
    let mut slot = Some(f);
    // SAFETY: `slot` is what `call_once` expects.
    unsafe { realm_rs_try_catch_invalid_argument(call_once::<F>, (&raw mut slot).cast()) }
}

// `noexcept` for Rust code.
//
// A C++ exception that reaches the frame of a `noexcept` function calls
// `std::terminate` with the exception active, so the verbose terminate
// handler prints its type and `what()`. GCC gets this by giving the function
// an LSDA whose call-site table does not cover the call: the personality
// routine then reports a handler in phase 1 and `__cxa_call_terminate`s in
// phase 2. `realm_rs_call_noexcept(f, d)` is such a frame around `f(d)`.
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl realm_rs_call_noexcept",
    ".hidden realm_rs_call_noexcept",
    ".type realm_rs_call_noexcept, @function",
    "realm_rs_call_noexcept:",
    ".cfi_startproc",
    ".cfi_personality 0x9b, DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b, .Lrrcn_lsda",
    "endbr64",
    "movq %rdi, %rax",
    "subq $8, %rsp",
    ".cfi_def_cfa_offset 16",
    "movq %rsi, %rdi",
    "call *%rax",
    "addq $8, %rsp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".cfi_endproc",
    ".size realm_rs_call_noexcept, .-realm_rs_call_noexcept",
    ".section .gcc_except_table,\"a\",@progbits",
    ".Lrrcn_lsda:",
    ".byte 0xff",
    ".byte 0xff",
    ".byte 0x1",
    ".uleb128 0",
    ".text",
    options(att_syntax)
);

extern "C-unwind" {
    fn realm_rs_call_noexcept(f: unsafe extern "C-unwind" fn(*mut u8), data: *mut u8);
}

/// Runs `f` as the body of a C++ `noexcept` function: a C++ exception that
/// escapes it calls `std::terminate`.
pub(crate) fn noexcept<R, F: FnOnce() -> R>(f: F) -> R {
    fn call<F: FnOnce()>(f: F) {
        let mut slot = Some(f);
        // SAFETY: `slot` is what `call_once` expects.
        unsafe { realm_rs_call_noexcept(call_once::<F>, (&raw mut slot).cast()) }
    }
    let mut result = None;
    call(|| result = Some(f()));
    result.unwrap()
}

// `operator new` / `operator new[]` throw `std::bad_alloc` on failure, so they
// are bound once here with an unwinding ABI and shared by every module.
extern "C-unwind" {
    #[link_name = "_Znwm"]
    pub(crate) fn operator_new(n: usize) -> *mut u8;
    #[link_name = "_Znam"]
    pub(crate) fn operator_new_array(n: usize) -> *mut u8;
}

extern "C" {
    /// Sized `operator delete(void*, size_t)`.
    #[link_name = "_ZdlPvm"]
    pub(crate) fn operator_delete(p: *mut u8, n: usize);
}
