//! C++ `catch` frames for `db.cpp`, GCC 13 -O2 output (hot/cold split off,
//! labels renamed, the type-table entries point at local slots) for
//!
//!     extern "C" void realm_rs_db_catch_invalid_database(void (*f)(void*), void* d,
//!                                                        void (*h)(const void*, void*))
//!     { try { f(d); } catch (const realm::InvalidDatabase& e) { h(&e, d); throw; } }
//!
//!     extern "C" bool realm_rs_db_catch_file_access(void (*f)(void*), void* d,
//!                                                   bool (*h)(const void*, void*))
//!     { try { f(d); } catch (const realm::FileAccessError& e) { if (h(&e, d)) throw; return true; }
//!       return false; }
//!
//! plus `catch (const SlabAlloc::Retry&) {}` through `try_catch_type!`.

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl realm_rs_db_catch_invalid_database",
    ".hidden realm_rs_db_catch_invalid_database",
    ".type realm_rs_db_catch_invalid_database, @function",
    "realm_rs_db_catch_invalid_database:",
    ".Ldbc_FB0:",
    ".cfi_startproc",
    ".cfi_personality 0x9b,DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b,.Ldbc_LSDA0",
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
    ".Ldbc_EHB0:",
    "call *%rax",
    ".Ldbc_EHE0:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Ldbc_5:",
    ".cfi_restore_state",
    "endbr64",
    "subq $1, %rdx",
    "movq %rax, %rdi",
    "jne .Ldbc_9",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rsi",
    "movq %rax, %rdi",
    ".Ldbc_EHB1:",
    "call *%rbp",
    "call __cxa_rethrow@PLT",
    ".Ldbc_EHE1:",
    ".Ldbc_6:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Ldbc_9:",
    ".Ldbc_EHB2:",
    "call _Unwind_Resume@PLT",
    ".Ldbc_EHE2:",
    ".cfi_endproc",
    ".Ldbc_FE0:",
    ".globl __gxx_personality_v0",
    ".section .gcc_except_table,\"a\",@progbits",
    ".align 4",
    ".Ldbc_LSDA0:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Ldbc_LSDATT0-.Ldbc_LSDATTD0",
    ".Ldbc_LSDATTD0:",
    ".byte 0x1",
    ".uleb128 .Ldbc_LSDACSE0-.Ldbc_LSDACSB0",
    ".Ldbc_LSDACSB0:",
    ".uleb128 .Ldbc_EHB0-.Ldbc_FB0",
    ".uleb128 .Ldbc_EHE0-.Ldbc_EHB0",
    ".uleb128 .Ldbc_5-.Ldbc_FB0",
    ".uleb128 0x1",
    ".uleb128 .Ldbc_EHB1-.Ldbc_FB0",
    ".uleb128 .Ldbc_EHE1-.Ldbc_EHB1",
    ".uleb128 .Ldbc_6-.Ldbc_FB0",
    ".uleb128 0",
    ".uleb128 .Ldbc_EHB2-.Ldbc_FB0",
    ".uleb128 .Ldbc_EHE2-.Ldbc_EHB2",
    ".uleb128 0",
    ".uleb128 0",
    ".Ldbc_LSDACSE0:",
    ".byte 0x1",
    ".byte 0",
    ".align 4",
    ".long .Ldbc_ti_invdb-.",
    ".Ldbc_LSDATT0:",
    ".text",
    ".size realm_rs_db_catch_invalid_database, .-realm_rs_db_catch_invalid_database",
    ".p2align 4",
    ".globl realm_rs_db_catch_file_access",
    ".hidden realm_rs_db_catch_file_access",
    ".type realm_rs_db_catch_file_access, @function",
    "realm_rs_db_catch_file_access:",
    ".Ldbc_FB1:",
    ".cfi_startproc",
    ".cfi_personality 0x9b,DW.ref.__gxx_personality_v0",
    ".cfi_lsda 0x1b,.Ldbc_LSDA1",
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
    ".Ldbc_EHB3:",
    "call *%rax",
    ".Ldbc_EHE3:",
    "xorl %eax, %eax",
    ".Ldbc_11:",
    "addq $8, %rsp",
    ".cfi_remember_state",
    ".cfi_def_cfa_offset 24",
    "popq %rbx",
    ".cfi_def_cfa_offset 16",
    "popq %rbp",
    ".cfi_def_cfa_offset 8",
    "ret",
    ".Ldbc_17:",
    ".cfi_restore_state",
    "endbr64",
    "subq $1, %rdx",
    "movq %rax, %rdi",
    "jne .Ldbc_20",
    "call __cxa_begin_catch@PLT",
    "movq %rbx, %rsi",
    "movq %rax, %rdi",
    ".Ldbc_EHB4:",
    "call *%rbp",
    "testb %al, %al",
    "je .Ldbc_14",
    "call __cxa_rethrow@PLT",
    ".Ldbc_EHE4:",
    ".Ldbc_18:",
    "endbr64",
    "movq %rax, %rbx",
    "call __cxa_end_catch@PLT",
    "movq %rbx, %rdi",
    ".Ldbc_20:",
    ".Ldbc_EHB5:",
    "call _Unwind_Resume@PLT",
    ".Ldbc_14:",
    "call __cxa_end_catch@PLT",
    ".Ldbc_EHE5:",
    "movl $1, %eax",
    "jmp .Ldbc_11",
    ".cfi_endproc",
    ".Ldbc_FE1:",
    ".section .gcc_except_table",
    ".align 4",
    ".Ldbc_LSDA1:",
    ".byte 0xff",
    ".byte 0x9b",
    ".uleb128 .Ldbc_LSDATT1-.Ldbc_LSDATTD1",
    ".Ldbc_LSDATTD1:",
    ".byte 0x1",
    ".uleb128 .Ldbc_LSDACSE1-.Ldbc_LSDACSB1",
    ".Ldbc_LSDACSB1:",
    ".uleb128 .Ldbc_EHB3-.Ldbc_FB1",
    ".uleb128 .Ldbc_EHE3-.Ldbc_EHB3",
    ".uleb128 .Ldbc_17-.Ldbc_FB1",
    ".uleb128 0x1",
    ".uleb128 .Ldbc_EHB4-.Ldbc_FB1",
    ".uleb128 .Ldbc_EHE4-.Ldbc_EHB4",
    ".uleb128 .Ldbc_18-.Ldbc_FB1",
    ".uleb128 0",
    ".uleb128 .Ldbc_EHB5-.Ldbc_FB1",
    ".uleb128 .Ldbc_EHE5-.Ldbc_EHB5",
    ".uleb128 0",
    ".uleb128 0",
    ".Ldbc_LSDACSE1:",
    ".byte 0x1",
    ".byte 0",
    ".align 4",
    ".long .Ldbc_ti_fae-.",
    ".Ldbc_LSDATT1:",
    ".text",
    ".size realm_rs_db_catch_file_access, .-realm_rs_db_catch_file_access",
    ".section .data.rel.ro.realm_rs_db_catch,\"aw\",@progbits",
    ".p2align 3",
    ".Ldbc_ti_invdb:",
    ".quad _ZTIN5realm15InvalidDatabaseE",
    ".Ldbc_ti_fae:",
    ".quad _ZTIN5realm15FileAccessErrorE",
    ".text",
    options(att_syntax)
);

crate::cxx::try_catch_type!(realm_rs_db_catch_retry, "_ZTIN5realm9SlabAlloc5RetryE");

extern "C-unwind" {
    fn realm_rs_db_catch_invalid_database(
        f: unsafe extern "C-unwind" fn(*mut u8),
        d: *mut u8,
        h: unsafe extern "C-unwind" fn(*const u8, *mut u8),
    );
    fn realm_rs_db_catch_file_access(
        f: unsafe extern "C-unwind" fn(*mut u8),
        d: *mut u8,
        h: unsafe extern "C-unwind" fn(*const u8, *mut u8) -> bool,
    ) -> bool;
    fn realm_rs_db_catch_retry(f: unsafe extern "C-unwind" fn(*mut u8), d: *mut u8) -> bool;
}

struct Slot<F, H> {
    f: Option<F>,
    h: Option<H>,
}

/// `try { body(); } catch (const SlabAlloc::Retry&) { return true; }`
pub(super) fn catch_retry<F: FnOnce()>(body: F) -> bool {
    unsafe extern "C-unwind" fn tramp<F: FnOnce()>(d: *mut u8) {
        ((*(d as *mut Option<F>)).take().unwrap())()
    }
    let mut slot = Some(body);
    unsafe { realm_rs_db_catch_retry(tramp::<F>, (&raw mut slot).cast()) }
}

/// `try { body(); } catch (const InvalidDatabase& e) { handler(&e); throw; }`
pub(super) fn catch_invalid_database<F: FnOnce(), H: FnOnce(*const u8)>(body: F, handler: H) {
    unsafe extern "C-unwind" fn tramp<F: FnOnce(), H: FnOnce(*const u8)>(d: *mut u8) {
        ((*(d as *mut Slot<F, H>)).f.take().unwrap())()
    }
    unsafe extern "C-unwind" fn hand<F: FnOnce(), H: FnOnce(*const u8)>(e: *const u8, d: *mut u8) {
        ((*(d as *mut Slot<F, H>)).h.take().unwrap())(e)
    }
    let mut slot = Slot { f: Some(body), h: Some(handler) };
    unsafe { realm_rs_db_catch_invalid_database(tramp::<F, H>, (&raw mut slot).cast(), hand::<F, H>) }
}

/// `try { body(); } catch (const FileAccessError& e) { if (handler(&e)) throw; return true; } return false;`
pub(super) fn catch_file_access<F: FnOnce(), H: FnOnce(*const u8) -> bool>(body: F, handler: H) -> bool {
    unsafe extern "C-unwind" fn tramp<F: FnOnce(), H: FnOnce(*const u8) -> bool>(d: *mut u8) {
        ((*(d as *mut Slot<F, H>)).f.take().unwrap())()
    }
    unsafe extern "C-unwind" fn hand<F: FnOnce(), H: FnOnce(*const u8) -> bool>(e: *const u8, d: *mut u8) -> bool {
        ((*(d as *mut Slot<F, H>)).h.take().unwrap())(e)
    }
    let mut slot = Slot { f: Some(body), h: Some(handler) };
    unsafe { realm_rs_db_catch_file_access(tramp::<F, H>, (&raw mut slot).cast(), hand::<F, H>) }
}
