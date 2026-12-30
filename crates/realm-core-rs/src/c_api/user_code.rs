//! Calls the functions of the user of the C API.
//!
//! They can be C++ and throw an exception, which must go through this crate to the caller of the C API. Rust cannot
//! catch it, so [`call`] makes an [`Error`] of it.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::{c_char, CStr};

use crate::error::{Class, Error};

/// The classes that the frame below catches, in the order of its clauses.
const CLASSES: [Class; 7] = [
    Class::StdInvalidArgument,
    Class::StdOutOfRange,
    Class::StdLogicError,
    Class::StdRuntimeError,
    Class::StdBadAlloc,
    Class::StdException,
    Class::Unknown,
];

/// A C++ object that derives from `std::exception`.
#[repr(C)]
struct StdException {
    methods: &'static StdExceptionMethods,
}

/// The virtual functions of a `std::exception`.
#[repr(C)]
struct StdExceptionMethods {
    destructors: [usize; 2],
    what: unsafe extern "C" fn(&StdException) -> *const c_char,
}

/// What [`call`] shares with the functions that the frame calls.
struct Call<F, R> {
    function: Option<F>,
    result: Option<Result<R, Error>>,
}

extern "C-unwind" {
    /// `try { run(call); } catch (T_n& e) { handle(call, n, &e); }`, with n from 1. The last one is `catch (...)`.
    fn realm_rs_catch_user_exception(
        run: unsafe extern "C-unwind" fn(*mut u8),
        call: *mut u8,
        handle: unsafe extern "C-unwind" fn(*mut u8, u32, *const StdException),
    ) -> u32;
}

// The frame, laid out as GCC lays out such a function: one call site (the call of `run`), whose action chain lists the
// clauses. The landing pad begins the catch, calls `handle`, and ends the catch. If `handle` unwinds, a cleanup pad ends
// the catch and resumes. The code has the labels of the call sites and the pads.
macro_rules! frame {
    ([$($code:literal,)*] $($options:tt)*) => {
        core::arch::global_asm!(
            ".text",
            ".p2align 4",
            ".globl realm_rs_catch_user_exception",
            ".hidden realm_rs_catch_user_exception",
            ".type realm_rs_catch_user_exception, %function",
            "realm_rs_catch_user_exception:",
            ".Lrrcue_fb:",
            ".cfi_startproc",
            ".cfi_personality 0x9b, DW.ref.__gxx_personality_v0",
            ".cfi_lsda 0x1b, .Lrrcue_lsda",
            $($code,)*
            ".Lrrcue_end:",
            ".cfi_endproc",
            ".size realm_rs_catch_user_exception, .-realm_rs_catch_user_exception",
            ".section .gcc_except_table,\"a\",%progbits",
            ".p2align 2",
            ".Lrrcue_lsda:",
            ".byte 0xff",
            ".byte 0x9b",
            ".uleb128 .Lrrcue_tt-.Lrrcue_ttd",
            ".Lrrcue_ttd:",
            ".byte 0x1",
            ".uleb128 .Lrrcue_cse-.Lrrcue_csb",
            ".Lrrcue_csb:",
            // the call of f: every clause (action record 1)
            ".uleb128 .Lrrcue_b0-.Lrrcue_fb",
            ".uleb128 .Lrrcue_e0-.Lrrcue_b0",
            ".uleb128 .Lrrcue_pad-.Lrrcue_fb",
            ".uleb128 0x1",
            // __cxa_begin_catch: no landing pad
            ".uleb128 .Lrrcue_e0-.Lrrcue_fb",
            ".uleb128 .Lrrcue_b1-.Lrrcue_e0",
            ".uleb128 0",
            ".uleb128 0",
            // the handler: end the catch, then resume (cleanup only)
            ".uleb128 .Lrrcue_b1-.Lrrcue_fb",
            ".uleb128 .Lrrcue_e1-.Lrrcue_b1",
            ".uleb128 .Lrrcue_pad2-.Lrrcue_fb",
            ".uleb128 0",
            // __cxa_end_catch and _Unwind_Resume: no landing pad
            ".uleb128 .Lrrcue_e1-.Lrrcue_fb",
            ".uleb128 .Lrrcue_end-.Lrrcue_e1",
            ".uleb128 0",
            ".uleb128 0",
            ".Lrrcue_cse:",
            // records 1..6: filter n, next record one byte on; record 7: filter 7, end
            ".byte 0x1, 0x1, 0x2, 0x1, 0x3, 0x1, 0x4, 0x1, 0x5, 0x1, 0x6, 0x1, 0x7, 0",
            ".p2align 2",
            // filter n is the n-th entry counting back from the end of the table
            ".long 0",
            ".long .Lrrcue_ti6-.",
            ".long .Lrrcue_ti5-.",
            ".long .Lrrcue_ti4-.",
            ".long .Lrrcue_ti3-.",
            ".long .Lrrcue_ti2-.",
            ".long .Lrrcue_ti1-.",
            ".Lrrcue_tt:",
            ".section .data.rel.local,\"aw\",%progbits",
            ".p2align 3",
            ".Lrrcue_ti1: .quad _ZTISt16invalid_argument",
            ".Lrrcue_ti2: .quad _ZTISt12out_of_range",
            ".Lrrcue_ti3: .quad _ZTISt11logic_error",
            ".Lrrcue_ti4: .quad _ZTISt13runtime_error",
            ".Lrrcue_ti5: .quad _ZTISt9bad_alloc",
            ".Lrrcue_ti6: .quad _ZTISt9exception",
            ".hidden DW.ref.__gxx_personality_v0",
            ".weak DW.ref.__gxx_personality_v0",
            ".section .data.rel.local.DW.ref.__gxx_personality_v0,\"awG\",%progbits,DW.ref.__gxx_personality_v0,comdat",
            ".p2align 3",
            ".type DW.ref.__gxx_personality_v0, %object",
            ".size DW.ref.__gxx_personality_v0, 8",
            "DW.ref.__gxx_personality_v0:",
            ".quad __gxx_personality_v0",
            ".text",
            $($options)*
        );
    };
}

#[cfg(target_arch = "x86_64")]
frame!(
    [
        "endbr64",
        "pushq %rbp",
        ".cfi_def_cfa_offset 16",
        ".cfi_offset 6, -16",
        "pushq %rbx",
        ".cfi_def_cfa_offset 24",
        ".cfi_offset 3, -24",
        "pushq %r12",
        ".cfi_def_cfa_offset 32",
        ".cfi_offset 12, -32",
        "movq %rdi, %rax",
        "movq %rsi, %rbx",
        "movq %rdx, %r12",
        "movq %rsi, %rdi",
        ".Lrrcue_b0:",
        "call *%rax",
        ".Lrrcue_e0:",
        "xorl %eax, %eax",
        ".Lrrcue_ret:",
        "popq %r12",
        ".cfi_remember_state",
        ".cfi_def_cfa_offset 24",
        "popq %rbx",
        ".cfi_def_cfa_offset 16",
        "popq %rbp",
        ".cfi_def_cfa_offset 8",
        "ret",
        ".Lrrcue_pad:",
        ".cfi_restore_state",
        "endbr64",
        // An error of this crate goes on: the exception class at (%rax) is "MOZ\0RUST".
        "movabsq $0x4d4f5a0052555354, %rcx",
        "cmpq %rcx, (%rax)",
        "je .Lrrcue_resume",
        "movq %rdx, %rbp",
        "movq %rax, %rdi",
        "call __cxa_begin_catch@PLT",
        "movq %rax, %rdx",
        "movl %ebp, %esi",
        "movq %rbx, %rdi",
        ".Lrrcue_b1:",
        "call *%r12",
        ".Lrrcue_e1:",
        "call __cxa_end_catch@PLT",
        "movl %ebp, %eax",
        "jmp .Lrrcue_ret",
        ".Lrrcue_pad2:",
        "endbr64",
        "movq %rax, %rbx",
        "call __cxa_end_catch@PLT",
        "movq %rbx, %rax",
        ".Lrrcue_resume:",
        "movq %rax, %rdi",
        "call _Unwind_Resume@PLT",
    ]
    options(att_syntax)
);

#[cfg(target_arch = "aarch64")]
frame!(
    [
        "stp x29, x30, [sp, #-48]!",
        ".cfi_def_cfa_offset 48",
        ".cfi_offset 29, -48",
        ".cfi_offset 30, -40",
        "stp x19, x20, [sp, #16]",
        ".cfi_offset 19, -32",
        ".cfi_offset 20, -24",
        "str x21, [sp, #32]",
        ".cfi_offset 21, -16",
        "mov x29, sp",
        "mov x8, x0",
        "mov x19, x1",
        "mov x20, x2",
        "mov x0, x1",
        ".Lrrcue_b0:",
        "blr x8",
        ".Lrrcue_e0:",
        "mov w0, wzr",
        ".Lrrcue_ret:",
        ".cfi_remember_state",
        "ldr x21, [sp, #32]",
        "ldp x19, x20, [sp, #16]",
        "ldp x29, x30, [sp], #48",
        ".cfi_def_cfa_offset 0",
        ".cfi_restore 19",
        ".cfi_restore 20",
        ".cfi_restore 21",
        ".cfi_restore 29",
        ".cfi_restore 30",
        "ret",
        ".Lrrcue_pad:",
        ".cfi_restore_state",
        // An error of this crate goes on: the exception class at [x0] is "MOZ\0RUST".
        "ldr x9, [x0]",
        "movz x10, #0x5354",
        "movk x10, #0x5255, lsl #16",
        "movk x10, #0x5a00, lsl #32",
        "movk x10, #0x4d4f, lsl #48",
        "cmp x9, x10",
        "b.eq .Lrrcue_resume",
        "mov x21, x1",
        "bl __cxa_begin_catch",
        "mov x2, x0",
        "mov w1, w21",
        "mov x0, x19",
        ".Lrrcue_b1:",
        "blr x20",
        ".Lrrcue_e1:",
        "bl __cxa_end_catch",
        "mov w0, w21",
        "b .Lrrcue_ret",
        ".Lrrcue_pad2:",
        "mov x19, x0",
        "bl __cxa_end_catch",
        "mov x0, x19",
        ".Lrrcue_resume:",
        "bl _Unwind_Resume",
    ]
);

/// # Safety
/// `call` must point to a `Call<F, R>`.
unsafe extern "C-unwind" fn run<F: FnOnce() -> R, R>(call: *mut u8) {
    // SAFETY: same contract.
    let call = unsafe { &mut *call.cast::<Call<F, R>>() };
    if let Some(function) = call.function.take() {
        call.result = Some(Ok(function())); // Throws
    }
}

/// # Safety
/// `call` must point to a `Call<F, R>`, and `exception` to an object of the class with this number.
unsafe extern "C-unwind" fn handle<F, R>(call: *mut u8, number: u32, exception: *const StdException) {
    let class = CLASSES[number as usize - 1];
    let error = if class == Class::Unknown {
        Error::foreign(class, b"Unknown error")
    } else {
        // SAFETY: same contract. The text lives as long as the exception.
        let message = unsafe { CStr::from_ptr(((*exception).methods.what)(&*exception)) };
        Error::foreign(class, message.to_bytes())
    };
    // SAFETY: same contract.
    unsafe { (*call.cast::<Call<F, R>>()).result = Some(Err(error)) };
}

/// Calls `function`, which calls a function of the user. If that throws a C++ exception, this throws an [`Error`].
pub(super) fn call<R>(function: impl FnOnce() -> R) -> R {
    fn call_with<F: FnOnce() -> R, R>(function: F) -> Option<Result<R, Error>> {
        let mut call = Call { function: Some(function), result: None };
        // SAFETY: both functions get this `Call`.
        unsafe { realm_rs_catch_user_exception(run::<F, R>, (&raw mut call).cast(), handle::<F, R>) }; // Throws
        call.result
    }
    match call_with(function) {
        Some(Ok(result)) => result,
        Some(Err(error)) => error.throw(), // Throws
        None => unreachable!("the function returns or throws"),
    }
}
