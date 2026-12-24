// The listener thread's `std::thread::_State_impl<...DaemonThread()::lambda>`
// and its `_M_run`, local to this object as in the oracle.
//
// `_M_run` is the lambda's try/catch around `DaemonThread::listen()`. The
// frame below is `g++ -O2 -S -fno-reorder-blocks-and-partition
// -fcf-protection=full` output for
//
//     extern "C" void realm_rs_ech_state_run(void* self) {{
//         void* d = *(void**)((char*)self + 8);
//         try {{ realm_rs_ech_listen(d); }}
//         catch (std::exception const& e) {{
//             fprintf(stderr, "uncaught exception in notifier thread: %s: %s\n",
//                     typeid(e).name(), e.what());
//             throw;
//         }}
//         catch (...) {{
//             fprintf(stderr, "uncaught exception in notifier thread\n");
//             throw;
//         }}
//     }}
//
// with the labels renamed. `DW.ref._ZTISt9exception` and
// `DW.ref.__gxx_personality_v0` are defined elsewhere in the crate.

    .section .rodata.realm_rs_ech_str,"aMS",@progbits,1
    .p2align 3
.Lech_LC0:
    .string "uncaught exception in notifier thread: %s: %s\n"
    .p2align 3
.Lech_LC1:
    .string "uncaught exception in notifier thread\n"

    .text
    .p2align 4
    .type realm_rs_ech_state_run, @function
realm_rs_ech_state_run:
.Lech_FB:
    .cfi_startproc
    .cfi_personality 0x9b,DW.ref.__gxx_personality_v0
    .cfi_lsda 0x1b,.Lech_LSDA
    endbr64
    pushq %rbx
    .cfi_def_cfa_offset 16
    .cfi_offset 3, -16
    movq 8(%rdi), %rdi
.Lech_EHB0:
    call realm_rs_ech_listen
.Lech_EHE0:
    popq %rbx
    .cfi_remember_state
    .cfi_def_cfa_offset 8
    ret
.Lech_7:
    .cfi_restore_state
    endbr64
    subq $1, %rdx
    movq %rax, %rdi
    je .Lech_13
    call __cxa_begin_catch@PLT
    movq stderr@GOTPCREL(%rip), %rdi
    movq (%rdi), %rdi
    leaq .Lech_LC1(%rip), %rdx
    movl $2, %esi
    xorl %eax, %eax
.Lech_EHB1:
    call __fprintf_chk@PLT
    call __cxa_rethrow@PLT
.Lech_EHE1:
.Lech_13:
    call __cxa_begin_catch@PLT
    movq %rax, %rbx
    movq (%rax), %rax
    movq %rbx, %rdi
    call *16(%rax)
    movq %rax, %r8
    movq (%rbx), %rax
    movq -8(%rax), %rax
    movq 8(%rax), %rcx
    cmpb $42, (%rcx)
    je .Lech_14
.Lech_4:
    movq stderr@GOTPCREL(%rip), %rdi
    movq (%rdi), %rdi
    leaq .Lech_LC0(%rip), %rdx
    movl $2, %esi
    xorl %eax, %eax
.Lech_EHB2:
    call __fprintf_chk@PLT
    call __cxa_rethrow@PLT
.Lech_EHE2:
.Lech_14:
    addq $1, %rcx
    jmp .Lech_4
.Lech_9:
    endbr64
    movq %rax, %rbx
    call __cxa_end_catch@PLT
    movq %rbx, %rdi
.Lech_EHB3:
    call _Unwind_Resume@PLT
.Lech_8:
    endbr64
    movq %rax, %rbx
    call __cxa_end_catch@PLT
    movq %rbx, %rdi
    call _Unwind_Resume@PLT
.Lech_EHE3:
    .cfi_endproc
    .size realm_rs_ech_state_run, .-realm_rs_ech_state_run

    .globl __gxx_personality_v0
    .section .gcc_except_table,"a",@progbits
    .p2align 2
.Lech_LSDA:
    .byte 0xff
    .byte 0x9b
    .uleb128 .Lech_LSDATT-.Lech_LSDATTD
.Lech_LSDATTD:
    .byte 0x1
    .uleb128 .Lech_LSDACSE-.Lech_LSDACSB
.Lech_LSDACSB:
    .uleb128 .Lech_EHB0-.Lech_FB
    .uleb128 .Lech_EHE0-.Lech_EHB0
    .uleb128 .Lech_7-.Lech_FB
    .uleb128 0x3
    .uleb128 .Lech_EHB1-.Lech_FB
    .uleb128 .Lech_EHE1-.Lech_EHB1
    .uleb128 .Lech_9-.Lech_FB
    .uleb128 0
    .uleb128 .Lech_EHB2-.Lech_FB
    .uleb128 .Lech_EHE2-.Lech_EHB2
    .uleb128 .Lech_8-.Lech_FB
    .uleb128 0
    .uleb128 .Lech_EHB3-.Lech_FB
    .uleb128 .Lech_EHE3-.Lech_EHB3
    .uleb128 0
    .uleb128 0
.Lech_LSDACSE:
    .byte 0x2
    .byte 0
    .byte 0x1
    .byte 0x7d
    .p2align 2
    .long 0
    .long DW.ref._ZTISt9exception-.
.Lech_LSDATT:

// --- _State_impl RTTI and vtable (local, as in the oracle) -------------------

    .section .rodata.realm_rs_ech_ts,"a"
    .p2align 4
realm_rs_ech_state_ts:
    .asciz "NSt6thread11_State_implINS_8_InvokerISt5tupleIJZN12_GLOBAL__N_112DaemonThreadC4EvEUlvE_EEEEEE"

    .section .data.rel.ro.realm_rs_ech_rtti,"aw"
    .p2align 3
realm_rs_ech_state_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_ech_state_ts
    .quad _ZTINSt6thread6_StateE

    .globl realm_rs_ech_state_vtable
    .hidden realm_rs_ech_state_vtable
    .p2align 3
realm_rs_ech_state_vtable:
    .quad 0
    .quad realm_rs_ech_state_ti
    .quad realm_rs_ech_state_d1
    .quad realm_rs_ech_state_d0
    .quad realm_rs_ech_state_run
