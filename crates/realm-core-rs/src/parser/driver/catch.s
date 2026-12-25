	.text
	.section	.text.unlikely,"ax",@progbits
.Ldrv_COLDB0:
	.text
.Ldrv_HOTB0:
	.p2align 4
	.globl	realm_rs_drv_catch_runtime_error
	.hidden	realm_rs_drv_catch_runtime_error
	.type	realm_rs_drv_catch_runtime_error, @function
realm_rs_drv_catch_runtime_error:
.Ldrv_FB1494:
	.cfi_startproc
	.cfi_personality 0x9b,.Ldrv_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Ldrv_LSDA1494
	endbr64
	pushq	%rbp
	.cfi_def_cfa_offset 16
	.cfi_offset 6, -16
	movq	%rdi, %rax
	movq	%rsi, %rbp
	movq	%rdx, %rdi
	pushq	%rbx
	.cfi_def_cfa_offset 24
	.cfi_offset 3, -24
	movq	%rdx, %rbx
	subq	$8, %rsp
	.cfi_def_cfa_offset 32
.Ldrv_EHB0:
	call	*%rax
.Ldrv_EHE0:
	xorl	%eax, %eax
.Ldrv_1:
	addq	$8, %rsp
	.cfi_remember_state
	.cfi_def_cfa_offset 24
	popq	%rbx
	.cfi_def_cfa_offset 16
	popq	%rbp
	.cfi_def_cfa_offset 8
	ret
.Ldrv_6:
	.cfi_restore_state
	endbr64
	movq	%rax, %rdi
	movq	%rdx, %rax
	jmp	.Ldrv_2
	.globl	__gxx_personality_v0
	.section	.gcc_except_table,"a",@progbits
	.align 4
.Ldrv_LSDA1494:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Ldrv_LSDATT1494-.Ldrv_LSDATTD1494
.Ldrv_LSDATTD1494:
	.byte	0x1
	.uleb128 .Ldrv_LSDACSE1494-.Ldrv_LSDACSB1494
.Ldrv_LSDACSB1494:
	.uleb128 .Ldrv_EHB0-.Ldrv_FB1494
	.uleb128 .Ldrv_EHE0-.Ldrv_EHB0
	.uleb128 .Ldrv_6-.Ldrv_FB1494
	.uleb128 0x1
.Ldrv_LSDACSE1494:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Ldrv_dwref._ZTISt13runtime_error-.
.Ldrv_LSDATT1494:
	.text
	.cfi_endproc
	.section	.text.unlikely
	.cfi_startproc
	.cfi_personality 0x9b,.Ldrv_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Ldrv_LSDAC1494
	.type	realm_rs_drv_catch_runtime_error.cold, @function
realm_rs_drv_catch_runtime_error.cold:
.Ldrv_FSB1494:
.Ldrv_2:
	.cfi_def_cfa_offset 32
	.cfi_offset 3, -24
	.cfi_offset 6, -16
	subq	$1, %rax
	jne	.Ldrv_10
	call	__cxa_begin_catch@PLT
	movq	%rbx, %rdi
	movq	%rax, %rsi
.Ldrv_EHB1:
	call	*%rbp
.Ldrv_EHE1:
	call	__cxa_end_catch@PLT
	movl	$1, %eax
	jmp	.Ldrv_1
.Ldrv_10:
.Ldrv_EHB2:
	call	_Unwind_Resume@PLT
.Ldrv_7:
	endbr64
	movq	%rax, %rbx
	call	__cxa_end_catch@PLT
	movq	%rbx, %rdi
	call	_Unwind_Resume@PLT
.Ldrv_EHE2:
	.cfi_endproc
.Ldrv_FE1494:
	.section	.gcc_except_table
	.align 4
.Ldrv_LSDAC1494:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Ldrv_LSDATTC1494-.Ldrv_LSDATTDC1494
.Ldrv_LSDATTDC1494:
	.byte	0x1
	.uleb128 .Ldrv_LSDACSEC1494-.Ldrv_LSDACSBC1494
.Ldrv_LSDACSBC1494:
	.uleb128 .Ldrv_EHB1-.Ldrv_COLDB0
	.uleb128 .Ldrv_EHE1-.Ldrv_EHB1
	.uleb128 .Ldrv_7-.Ldrv_COLDB0
	.uleb128 0
	.uleb128 .Ldrv_EHB2-.Ldrv_COLDB0
	.uleb128 .Ldrv_EHE2-.Ldrv_EHB2
	.uleb128 0
	.uleb128 0
.Ldrv_LSDACSEC1494:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Ldrv_dwref._ZTISt13runtime_error-.
.Ldrv_LSDATTC1494:
	.section	.text.unlikely
	.text
	.size	realm_rs_drv_catch_runtime_error, .-realm_rs_drv_catch_runtime_error
	.section	.text.unlikely
	.size	realm_rs_drv_catch_runtime_error.cold, .-realm_rs_drv_catch_runtime_error.cold
.Ldrv_COLDE0:
	.text
.Ldrv_HOTE0:
	.section	.data.rel.local.realm_rs_drv_dwref,"aw",@progbits
	.align 8
.Ldrv_dwref._ZTISt13runtime_error:
	.quad	_ZTISt13runtime_error
	.section	.data.rel.local.realm_rs_drv_dwref,"aw",@progbits
	.align 8
.Ldrv_dwref.__gxx_personality_v0:
	.quad	__gxx_personality_v0
	.text
