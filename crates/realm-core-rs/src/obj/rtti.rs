//! The destructor of `ObjCollectionBase<LstBase>`.

// `ObjCollectionBase<LstBase>::~ObjCollectionBase()` (D2/D1). obj.cpp.o was
// the last C++ definer the unwind probe extracted; every other definer is a
// ported .o, so the Rust stack must define it strongly. Mirrors the oracle
// body: reset both vptrs, free the ObjList key vector, run ~ObjList, reset the
// primary vptr to CollectionBase's and tail-call ~Collection.
core::arch::global_asm!(
    ".pushsection .text.realm_rs_ocb_lst_d2,\"ax\",@progbits",
    ".hidden _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev",
    ".globl _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev",
    ".type _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev,@function",
    "_ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev:",
    "    .cfi_startproc",
    "    pushq %rbx",
    "    .cfi_def_cfa_offset 16",
    "    .cfi_offset %rbx, -16",
    "    movq %rdi, %rbx",
    "    leaq _ZTVN5realm17ObjCollectionBaseINS_7LstBaseEEE+0x10(%rip), %rax",
    "    movq %rax, (%rdi)",
    "    leaq _ZTVN5realm17ObjCollectionBaseINS_7LstBaseEEE+0x1c0(%rip), %rax",
    "    movq %rax, 8(%rdi)",
    "    movq 0x10(%rdi), %rdi",
    "    testq %rdi, %rdi",
    "    je 1f",
    "    movq 0x20(%rbx), %rsi",
    "    subq %rdi, %rsi",
    "    call _ZdlPvm@PLT",
    "1:",
    "    leaq 8(%rbx), %rdi",
    "    call _ZN5realm7ObjListD2Ev@PLT",
    "    leaq _ZTVN5realm14CollectionBaseE+0x10(%rip), %rax",
    "    movq %rax, (%rbx)",
    "    movq %rbx, %rdi",
    "    popq %rbx",
    "    .cfi_def_cfa_offset 8",
    "    jmp _ZN5realm10CollectionD2Ev@PLT",
    "    .cfi_endproc",
    ".size _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev, .-_ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev",
    ".popsection",
    options(att_syntax)
);
