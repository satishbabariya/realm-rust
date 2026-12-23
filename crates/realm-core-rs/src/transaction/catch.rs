//! C++ `catch` frame for `transaction.cpp`, GCC 13 -O2 output (hot/cold split
//! off, labels renamed, the type-table entry points at a local slot) for
//!
//!     extern "C" bool realm_rs_tx_catch_std_exception(void (*f)(void*), void* d,
//!                                                     bool (*h)(const void*, void*))
//!     { try { f(d); } catch (const std::exception& e) { if (h(&e, d)) throw; return true; }
//!       return false; }
//!
//! (the same shape as `db/catch.rs`'s `FileAccessError` frame). The handler
//! runs between `__cxa_begin_catch` and `__cxa_end_catch`, so
//! `std::current_exception()` inside it sees the caught exception.

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl realm_rs_tx_catch_std_exception",
    ".hidden realm_rs_tx_catch_std_exception",
    ".type realm_rs_tx_catch_std_exception, @function",
    "realm_rs_tx_catch_std_exception:",
    ".Ltxc_FB1:",
    ".cfi_startproc",
    ".cfi_personality 0x9b,DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b,.Ltxc_LSDA1",
    "endbr64",
    "pushq %rbp",
    ".cfi_def_cfa_offset 16",
    ".cfi_offset 6, -16",
    "movq %rdi, %rax",
    "movq %rdx, %rbp",
    "movq %rsi, %rdi",
    "pushq %rbx",
    ".cfi_def_cfa_offset 24",
    ".cfi_offset 3, -24",
    "movq %rsi, %rbx",
    "subq $8, %rsp",
    ".cfi_def_cfa_offset 32",
    ".Ltxc_EHB3:",
    "call *%rax",
    ".Ltxc_EHE3:",
    "xorl %eax, %eax",
    ".Ltxc_11:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Ltxc_17:",
    ".cfi_restore_state",
    "endbr64",
    "subq $1, %rdx",
    "movq %rax, %rdi",
    "jne .Ltxc_20",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rsi",
    "movq %rax, %rdi",
    ".Ltxc_EHB4:",
    "call *%rbp",
    "testb %al, %al",
    "je .Ltxc_14",
    "call __cxa_rethrow@PLT",
    ".Ltxc_EHE4:",
    ".Ltxc_18:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Ltxc_20:",
    ".Ltxc_EHB5:",
    "call _Unwind_Resume@PLT",
    ".Ltxc_14:",
    "call __cxa_end_catch@PLT",
    ".Ltxc_EHE5:",
    "movl $1, %eax",
    "jmp .Ltxc_11",
    ".cfi_endproc",
    ".Ltxc_FE1:",
    ".section .gcc_except_table,\"a\",@progbits",
    ".align 4",
    ".Ltxc_LSDA1:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Ltxc_LSDATT1-.Ltxc_LSDATTD1",
    ".Ltxc_LSDATTD1:",
    ".byte 0x1",
    ".uleb128 .Ltxc_LSDACSE1-.Ltxc_LSDACSB1",
    ".Ltxc_LSDACSB1:",
    ".uleb128 .Ltxc_EHB3-.Ltxc_FB1",
    ".uleb128 .Ltxc_EHE3-.Ltxc_EHB3",
    ".uleb128 .Ltxc_17-.Ltxc_FB1",
    ".uleb128 0x1",
    ".uleb128 .Ltxc_EHB4-.Ltxc_FB1",
    ".uleb128 .Ltxc_EHE4-.Ltxc_EHB4",
    ".uleb128 .Ltxc_18-.Ltxc_FB1",
    ".uleb128 0",
    ".uleb128 .Ltxc_EHB5-.Ltxc_FB1",
    ".uleb128 .Ltxc_EHE5-.Ltxc_EHB5",
    ".uleb128 0",
    ".uleb128 0",
    ".Ltxc_LSDACSE1:",
    ".byte 0x1",
    ".byte 0",
    ".align 4",
    ".long .Ltxc_ti_exc-.",
    ".Ltxc_LSDATT1:",
    ".text",
    ".size realm_rs_tx_catch_std_exception, .-realm_rs_tx_catch_std_exception",
    ".section .data.rel.ro.realm_rs_tx_catch,\"aw\",@progbits",
    ".p2align 3",
    ".Ltxc_ti_exc:",
    ".quad _ZTISt9exception",
    ".text",
    options(att_syntax)
);

extern "C-unwind" {
    fn realm_rs_tx_catch_std_exception(
        f: unsafe extern "C-unwind" fn(*mut u8),
        d: *mut u8,
        h: unsafe extern "C-unwind" fn(*const u8, *mut u8) -> bool,
    ) -> bool;
    #[link_name = "_ZSt17current_exceptionv"]
    fn std_current_exception(ret: *mut *mut u8) -> *mut *mut u8;
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr10_M_releaseEv"]
    fn exception_ptr_release(p: *mut *mut u8);
}

struct Slot<F, H> {
    f: Option<F>,
    h: Option<H>,
}

/// `try { body(); } catch (const std::exception& e) { if (handler(&e)) throw; }`
/// Returns `true` if an exception was caught and swallowed.
pub(super) fn catch_std_exception<F: FnOnce(), H: FnOnce(*const u8) -> bool>(body: F, handler: H) -> bool {
    unsafe extern "C-unwind" fn tramp<F: FnOnce(), H: FnOnce(*const u8) -> bool>(d: *mut u8) {
        ((*(d as *mut Slot<F, H>)).f.take().unwrap())()
    }
    unsafe extern "C-unwind" fn hand<F: FnOnce(), H: FnOnce(*const u8) -> bool>(e: *const u8, d: *mut u8) -> bool {
        ((*(d as *mut Slot<F, H>)).h.take().unwrap())(e)
    }
    let mut slot = Slot { f: Some(body), h: Some(handler) };
    unsafe { realm_rs_tx_catch_std_exception(tramp::<F, H>, (&raw mut slot).cast(), hand::<F, H>) }
}

/// `e.what()` (the virtual at slot 2 of `std::exception`).
pub(super) unsafe fn exception_what(e: *const u8) -> *const u8 {
    let vptr = *(e as *const *const u8);
    let f: unsafe extern "C" fn(*const u8) -> *const u8 = core::mem::transmute(*(vptr.add(0x10) as *const *const u8));
    f(e)
}

/// `*dst = std::current_exception()` (exception_ptr move-assignment).
pub(super) unsafe fn current_exception_into(dst: *mut u8) {
    let mut tmp: *mut u8 = core::ptr::null_mut();
    std_current_exception(&mut tmp);
    let dst = dst as *mut *mut u8;
    let mut old = core::mem::replace(&mut *dst, tmp);
    if !old.is_null() {
        exception_ptr_release(&mut old);
    }
}
