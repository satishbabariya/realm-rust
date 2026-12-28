//! C++ `catch (const realm::Exception& e)` frame for `query.cpp` (the
//! `transaction/catch.rs` frame with another type-table entry): the handler
//! runs between `__cxa_begin_catch` and `__cxa_end_catch`.

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl realm_rs_query_catch_exception",
    ".hidden realm_rs_query_catch_exception",
    ".type realm_rs_query_catch_exception, @function",
    "realm_rs_query_catch_exception:",
    ".Lqyc_FB1:",
    ".cfi_startproc",
    ".cfi_personality 0x9b,DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b,.Lqyc_LSDA1",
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
    ".Lqyc_EHB3:",
    "call *%rax",
    ".Lqyc_EHE3:",
    "xorl %eax, %eax",
    ".Lqyc_11:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Lqyc_17:",
    ".cfi_restore_state",
    "endbr64",
    "subq $1, %rdx",
    "movq %rax, %rdi",
    "jne .Lqyc_20",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rsi",
    "movq %rax, %rdi",
    ".Lqyc_EHB4:",
    "call *%rbp",
    "testb %al, %al",
    "je .Lqyc_14",
    "call __cxa_rethrow@PLT",
    ".Lqyc_EHE4:",
    ".Lqyc_18:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Lqyc_20:",
    ".Lqyc_EHB5:",
    "call _Unwind_Resume@PLT",
    ".Lqyc_14:",
    "call __cxa_end_catch@PLT",
    ".Lqyc_EHE5:",
    "movl $1, %eax",
    "jmp .Lqyc_11",
    ".cfi_endproc",
    ".Lqyc_FE1:",
    ".section .gcc_except_table,\"a\",@progbits",
    ".align 4",
    ".Lqyc_LSDA1:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Lqyc_LSDATT1-.Lqyc_LSDATTD1",
    ".Lqyc_LSDATTD1:",
    ".byte 0x1",
    ".uleb128 .Lqyc_LSDACSE1-.Lqyc_LSDACSB1",
    ".Lqyc_LSDACSB1:",
    ".uleb128 .Lqyc_EHB3-.Lqyc_FB1",
    ".uleb128 .Lqyc_EHE3-.Lqyc_EHB3",
    ".uleb128 .Lqyc_17-.Lqyc_FB1",
    ".uleb128 0x1",
    ".uleb128 .Lqyc_EHB4-.Lqyc_FB1",
    ".uleb128 .Lqyc_EHE4-.Lqyc_EHB4",
    ".uleb128 .Lqyc_18-.Lqyc_FB1",
    ".uleb128 0",
    ".uleb128 .Lqyc_EHB5-.Lqyc_FB1",
    ".uleb128 .Lqyc_EHE5-.Lqyc_EHB5",
    ".uleb128 0",
    ".uleb128 0",
    ".Lqyc_LSDACSE1:",
    ".byte 0x1",
    ".byte 0",
    ".align 4",
    ".long .Lqyc_ti_exc-.",
    ".Lqyc_LSDATT1:",
    ".text",
    ".size realm_rs_query_catch_exception, .-realm_rs_query_catch_exception",
    ".section .data.rel.ro.realm_rs_query_catch,\"aw\",@progbits",
    ".p2align 3",
    ".Lqyc_ti_exc:",
    ".quad _ZTIN5realm9ExceptionE",
    ".text",
    options(att_syntax)
);

extern "C-unwind" {
    fn realm_rs_query_catch_exception(
        f: unsafe extern "C-unwind" fn(*mut u8),
        d: *mut u8,
        h: unsafe extern "C-unwind" fn(*const u8, *mut u8) -> bool,
    ) -> bool;
}

struct Slot<F, H> {
    f: Option<F>,
    h: Option<H>,
}

/// `try { body(); } catch (const realm::Exception& e) { if (handler(&e)) throw; }`
/// Returns `true` if an exception was caught and swallowed.
pub(crate) fn catch_exception<F: FnOnce(), H: FnOnce(*const u8) -> bool>(body: F, handler: H) -> bool {
    /// Runs the body closure.
    ///
    /// # Safety
    /// `d` points to this call's `Slot`.
    unsafe extern "C-unwind" fn tramp<F: FnOnce(), H: FnOnce(*const u8) -> bool>(d: *mut u8) {
        // SAFETY: the frame passes back the `Slot` it was given.
        let slot = unsafe { &mut *(d as *mut Slot<F, H>) };
        (slot.f.take().unwrap())()
    }
    /// Runs the handler closure.
    ///
    /// # Safety
    /// `d` points to this call's `Slot`.
    unsafe extern "C-unwind" fn hand<F: FnOnce(), H: FnOnce(*const u8) -> bool>(e: *const u8, d: *mut u8) -> bool {
        // SAFETY: the frame passes back the `Slot` it was given.
        let slot = unsafe { &mut *(d as *mut Slot<F, H>) };
        (slot.h.take().unwrap())(e)
    }
    let mut slot = Slot { f: Some(body), h: Some(handler) };
    // SAFETY: the frame calls `tramp`, then `hand` at most once, with `slot`.
    unsafe { realm_rs_query_catch_exception(tramp::<F, H>, (&raw mut slot).cast(), hand::<F, H>) }
}

/// `e.what()` (the virtual at slot 2 of `std::exception`).
///
/// # Safety
/// `e` points to a live `std::exception`.
pub(crate) unsafe fn exception_what(e: *const u8) -> *const u8 {
    // SAFETY: slot 2 of a `std::exception` vtable is `what() const`.
    unsafe {
        let vptr = *(e as *const *const u8);
        let f: unsafe extern "C" fn(*const u8) -> *const u8 = core::mem::transmute(*(vptr.add(0x10) as *const *const u8));
        f(e)
    }
}
