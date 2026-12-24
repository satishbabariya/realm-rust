	.text
	.section	.text.unlikely,"ax",@progbits
.Lsrc_COLDB0:
	.text
.Lsrc_HOTB0:
	.p2align 4
	.globl	realm_rs_catch_unsupported_schema_change
	.hidden	realm_rs_catch_unsupported_schema_change
	.type	realm_rs_catch_unsupported_schema_change, @function
realm_rs_catch_unsupported_schema_change:
.Lsrc_FB4689:
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDA4689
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
.Lsrc_EHB0:
	call	*%rax
.Lsrc_EHE0:
	xorl	%eax, %eax
.Lsrc_1:
	addq	$8, %rsp
	.cfi_remember_state
	.cfi_def_cfa_offset 24
	popq	%rbx
	.cfi_def_cfa_offset 16
	popq	%rbp
	.cfi_def_cfa_offset 8
	ret
.Lsrc_6:
	.cfi_restore_state
	endbr64
	movq	%rax, %rdi
	movq	%rdx, %rax
	jmp	.Lsrc_2
	.globl	__gxx_personality_v0
	.section	.gcc_except_table,"a",@progbits
	.align 4
.Lsrc_LSDA4689:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATT4689-.Lsrc_LSDATTD4689
.Lsrc_LSDATTD4689:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSE4689-.Lsrc_LSDACSB4689
.Lsrc_LSDACSB4689:
	.uleb128 .Lsrc_EHB0-.Lsrc_FB4689
	.uleb128 .Lsrc_EHE0-.Lsrc_EHB0
	.uleb128 .Lsrc_6-.Lsrc_FB4689
	.uleb128 0x1
.Lsrc_LSDACSE4689:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Lsrc_dwref._ZTIN5realm5_impl23UnsupportedSchemaChangeE-.
.Lsrc_LSDATT4689:
	.text
	.cfi_endproc
	.section	.text.unlikely
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDAC4689
	.type	realm_rs_catch_unsupported_schema_change.cold, @function
realm_rs_catch_unsupported_schema_change.cold:
.Lsrc_FSB4689:
.Lsrc_2:
	.cfi_def_cfa_offset 32
	.cfi_offset 3, -24
	.cfi_offset 6, -16
	subq	$1, %rax
	jne	.Lsrc_10
	call	__cxa_begin_catch@PLT
	movq	%rbx, %rdi
	movq	%rax, %rsi
.Lsrc_EHB1:
	call	*%rbp
.Lsrc_EHE1:
.Lsrc_EHB2:
	call	__cxa_end_catch@PLT
	movl	$1, %eax
	jmp	.Lsrc_1
.Lsrc_10:
	call	_Unwind_Resume@PLT
.Lsrc_EHE2:
.Lsrc_7:
	endbr64
	movq	%rax, %rbx
	call	__cxa_end_catch@PLT
	movq	%rbx, %rdi
.Lsrc_EHB3:
	call	_Unwind_Resume@PLT
.Lsrc_EHE3:
	.cfi_endproc
.Lsrc_FE4689:
	.section	.gcc_except_table
	.align 4
.Lsrc_LSDAC4689:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATTC4689-.Lsrc_LSDATTDC4689
.Lsrc_LSDATTDC4689:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSEC4689-.Lsrc_LSDACSBC4689
.Lsrc_LSDACSBC4689:
	.uleb128 .Lsrc_EHB1-.Lsrc_COLDB0
	.uleb128 .Lsrc_EHE1-.Lsrc_EHB1
	.uleb128 .Lsrc_7-.Lsrc_COLDB0
	.uleb128 0
	.uleb128 .Lsrc_EHB2-.Lsrc_COLDB0
	.uleb128 .Lsrc_EHE2-.Lsrc_EHB2
	.uleb128 0
	.uleb128 0
	.uleb128 .Lsrc_EHB3-.Lsrc_COLDB0
	.uleb128 .Lsrc_EHE3-.Lsrc_EHB3
	.uleb128 0
	.uleb128 0
.Lsrc_LSDACSEC4689:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Lsrc_dwref._ZTIN5realm5_impl23UnsupportedSchemaChangeE-.
.Lsrc_LSDATTC4689:
	.section	.text.unlikely
	.text
	.size	realm_rs_catch_unsupported_schema_change, .-realm_rs_catch_unsupported_schema_change
	.section	.text.unlikely
	.size	realm_rs_catch_unsupported_schema_change.cold, .-realm_rs_catch_unsupported_schema_change.cold
.Lsrc_COLDE0:
	.text
.Lsrc_HOTE0:
	.section	.text.unlikely
.Lsrc_COLDB1:
	.text
.Lsrc_HOTB1:
	.p2align 4
	.globl	realm_rs_catch_std_exception
	.hidden	realm_rs_catch_std_exception
	.type	realm_rs_catch_std_exception, @function
realm_rs_catch_std_exception:
.Lsrc_FB4690:
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDA4690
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
.Lsrc_EHB4:
	call	*%rax
.Lsrc_EHE4:
	xorl	%eax, %eax
.Lsrc_11:
	addq	$8, %rsp
	.cfi_remember_state
	.cfi_def_cfa_offset 24
	popq	%rbx
	.cfi_def_cfa_offset 16
	popq	%rbp
	.cfi_def_cfa_offset 8
	ret
.Lsrc_16:
	.cfi_restore_state
	endbr64
	movq	%rax, %rdi
	movq	%rdx, %rax
	jmp	.Lsrc_12
	.section	.gcc_except_table
	.align 4
.Lsrc_LSDA4690:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATT4690-.Lsrc_LSDATTD4690
.Lsrc_LSDATTD4690:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSE4690-.Lsrc_LSDACSB4690
.Lsrc_LSDACSB4690:
	.uleb128 .Lsrc_EHB4-.Lsrc_FB4690
	.uleb128 .Lsrc_EHE4-.Lsrc_EHB4
	.uleb128 .Lsrc_16-.Lsrc_FB4690
	.uleb128 0x1
.Lsrc_LSDACSE4690:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Lsrc_dwref._ZTISt9exception-.
.Lsrc_LSDATT4690:
	.text
	.cfi_endproc
	.section	.text.unlikely
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDAC4690
	.type	realm_rs_catch_std_exception.cold, @function
realm_rs_catch_std_exception.cold:
.Lsrc_FSB4690:
.Lsrc_12:
	.cfi_def_cfa_offset 32
	.cfi_offset 3, -24
	.cfi_offset 6, -16
	subq	$1, %rax
	jne	.Lsrc_19
	call	__cxa_begin_catch@PLT
	movq	%rbx, %rdi
	movq	%rax, %rsi
.Lsrc_EHB5:
	call	*%rbp
.Lsrc_EHE5:
	call	__cxa_end_catch@PLT
	movl	$1, %eax
	jmp	.Lsrc_11
.Lsrc_19:
.Lsrc_EHB6:
	call	_Unwind_Resume@PLT
.Lsrc_17:
	endbr64
	movq	%rax, %rbx
	call	__cxa_end_catch@PLT
	movq	%rbx, %rdi
	call	_Unwind_Resume@PLT
.Lsrc_EHE6:
	.cfi_endproc
.Lsrc_FE4690:
	.section	.gcc_except_table
	.align 4
.Lsrc_LSDAC4690:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATTC4690-.Lsrc_LSDATTDC4690
.Lsrc_LSDATTDC4690:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSEC4690-.Lsrc_LSDACSBC4690
.Lsrc_LSDACSBC4690:
	.uleb128 .Lsrc_EHB5-.Lsrc_COLDB1
	.uleb128 .Lsrc_EHE5-.Lsrc_EHB5
	.uleb128 .Lsrc_17-.Lsrc_COLDB1
	.uleb128 0
	.uleb128 .Lsrc_EHB6-.Lsrc_COLDB1
	.uleb128 .Lsrc_EHE6-.Lsrc_EHB6
	.uleb128 0
	.uleb128 0
.Lsrc_LSDACSEC4690:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Lsrc_dwref._ZTISt9exception-.
.Lsrc_LSDATTC4690:
	.section	.text.unlikely
	.text
	.size	realm_rs_catch_std_exception, .-realm_rs_catch_std_exception
	.section	.text.unlikely
	.size	realm_rs_catch_std_exception.cold, .-realm_rs_catch_std_exception.cold
.Lsrc_COLDE1:
	.text
.Lsrc_HOTE1:
	.section	.text.unlikely
.Lsrc_COLDB2:
	.text
.Lsrc_HOTB2:
	.p2align 4
	.globl	realm_rs_catch_file_access_error
	.hidden	realm_rs_catch_file_access_error
	.type	realm_rs_catch_file_access_error, @function
realm_rs_catch_file_access_error:
.Lsrc_FB4691:
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDA4691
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
.Lsrc_EHB7:
	call	*%rax
.Lsrc_EHE7:
	xorl	%eax, %eax
.Lsrc_20:
	addq	$8, %rsp
	.cfi_remember_state
	.cfi_def_cfa_offset 24
	popq	%rbx
	.cfi_def_cfa_offset 16
	popq	%rbp
	.cfi_def_cfa_offset 8
	ret
.Lsrc_25:
	.cfi_restore_state
	endbr64
	movq	%rax, %rdi
	movq	%rdx, %rax
	jmp	.Lsrc_21
	.section	.gcc_except_table
	.align 4
.Lsrc_LSDA4691:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATT4691-.Lsrc_LSDATTD4691
.Lsrc_LSDATTD4691:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSE4691-.Lsrc_LSDACSB4691
.Lsrc_LSDACSB4691:
	.uleb128 .Lsrc_EHB7-.Lsrc_FB4691
	.uleb128 .Lsrc_EHE7-.Lsrc_EHB7
	.uleb128 .Lsrc_25-.Lsrc_FB4691
	.uleb128 0x1
.Lsrc_LSDACSE4691:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Lsrc_dwref._ZTIN5realm15FileAccessErrorE-.
.Lsrc_LSDATT4691:
	.text
	.cfi_endproc
	.section	.text.unlikely
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDAC4691
	.type	realm_rs_catch_file_access_error.cold, @function
realm_rs_catch_file_access_error.cold:
.Lsrc_FSB4691:
.Lsrc_21:
	.cfi_def_cfa_offset 32
	.cfi_offset 3, -24
	.cfi_offset 6, -16
	subq	$1, %rax
	jne	.Lsrc_28
	call	__cxa_begin_catch@PLT
	movq	%rbx, %rdi
	movq	%rax, %rsi
.Lsrc_EHB8:
	call	*%rbp
.Lsrc_EHE8:
	call	__cxa_end_catch@PLT
	movl	$1, %eax
	jmp	.Lsrc_20
.Lsrc_28:
.Lsrc_EHB9:
	call	_Unwind_Resume@PLT
.Lsrc_26:
	endbr64
	movq	%rax, %rbx
	call	__cxa_end_catch@PLT
	movq	%rbx, %rdi
	call	_Unwind_Resume@PLT
.Lsrc_EHE9:
	.cfi_endproc
.Lsrc_FE4691:
	.section	.gcc_except_table
	.align 4
.Lsrc_LSDAC4691:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATTC4691-.Lsrc_LSDATTDC4691
.Lsrc_LSDATTDC4691:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSEC4691-.Lsrc_LSDACSBC4691
.Lsrc_LSDACSBC4691:
	.uleb128 .Lsrc_EHB8-.Lsrc_COLDB2
	.uleb128 .Lsrc_EHE8-.Lsrc_EHB8
	.uleb128 .Lsrc_26-.Lsrc_COLDB2
	.uleb128 0
	.uleb128 .Lsrc_EHB9-.Lsrc_COLDB2
	.uleb128 .Lsrc_EHE9-.Lsrc_EHB9
	.uleb128 0
	.uleb128 0
.Lsrc_LSDACSEC4691:
	.byte	0x1
	.byte	0
	.align 4
	.long	.Lsrc_dwref._ZTIN5realm15FileAccessErrorE-.
.Lsrc_LSDATTC4691:
	.section	.text.unlikely
	.text
	.size	realm_rs_catch_file_access_error, .-realm_rs_catch_file_access_error
	.section	.text.unlikely
	.size	realm_rs_catch_file_access_error.cold, .-realm_rs_catch_file_access_error.cold
.Lsrc_COLDE2:
	.text
.Lsrc_HOTE2:
	.section	.text.unlikely
.Lsrc_COLDB3:
	.text
.Lsrc_HOTB3:
	.p2align 4
	.globl	realm_rs_catch_all_with
	.hidden	realm_rs_catch_all_with
	.type	realm_rs_catch_all_with, @function
realm_rs_catch_all_with:
.Lsrc_FB4692:
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDA4692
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
.Lsrc_EHB10:
	call	*%rax
.Lsrc_EHE10:
	xorl	%eax, %eax
.Lsrc_29:
	addq	$8, %rsp
	.cfi_remember_state
	.cfi_def_cfa_offset 24
	popq	%rbx
	.cfi_def_cfa_offset 16
	popq	%rbp
	.cfi_def_cfa_offset 8
	ret
.Lsrc_33:
	.cfi_restore_state
	endbr64
	movq	%rax, %rdi
	jmp	.Lsrc_30
	.section	.gcc_except_table
	.align 4
.Lsrc_LSDA4692:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATT4692-.Lsrc_LSDATTD4692
.Lsrc_LSDATTD4692:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSE4692-.Lsrc_LSDACSB4692
.Lsrc_LSDACSB4692:
	.uleb128 .Lsrc_EHB10-.Lsrc_FB4692
	.uleb128 .Lsrc_EHE10-.Lsrc_EHB10
	.uleb128 .Lsrc_33-.Lsrc_FB4692
	.uleb128 0x1
.Lsrc_LSDACSE4692:
	.byte	0x1
	.byte	0
	.align 4
	.long	0

.Lsrc_LSDATT4692:
	.text
	.cfi_endproc
	.section	.text.unlikely
	.cfi_startproc
	.cfi_personality 0x9b,.Lsrc_dwref.__gxx_personality_v0
	.cfi_lsda 0x1b,.Lsrc_LSDAC4692
	.type	realm_rs_catch_all_with.cold, @function
realm_rs_catch_all_with.cold:
.Lsrc_FSB4692:
.Lsrc_30:
	.cfi_def_cfa_offset 32
	.cfi_offset 3, -24
	.cfi_offset 6, -16
	call	__cxa_begin_catch@PLT
	xorl	%esi, %esi
	movq	%rbx, %rdi
.Lsrc_EHB11:
	call	*%rbp
.Lsrc_EHE11:
.Lsrc_EHB12:
	call	__cxa_end_catch@PLT
.Lsrc_EHE12:
	movl	$1, %eax
	jmp	.Lsrc_29
.Lsrc_34:
	endbr64
	movq	%rax, %rbx
	call	__cxa_end_catch@PLT
	movq	%rbx, %rdi
.Lsrc_EHB13:
	call	_Unwind_Resume@PLT
.Lsrc_EHE13:
	.cfi_endproc
.Lsrc_FE4692:
	.section	.gcc_except_table
	.align 4
.Lsrc_LSDAC4692:
	.byte	0xff
	.byte	0x9b
	.uleb128 .Lsrc_LSDATTC4692-.Lsrc_LSDATTDC4692
.Lsrc_LSDATTDC4692:
	.byte	0x1
	.uleb128 .Lsrc_LSDACSEC4692-.Lsrc_LSDACSBC4692
.Lsrc_LSDACSBC4692:
	.uleb128 .Lsrc_EHB11-.Lsrc_COLDB3
	.uleb128 .Lsrc_EHE11-.Lsrc_EHB11
	.uleb128 .Lsrc_34-.Lsrc_COLDB3
	.uleb128 0
	.uleb128 .Lsrc_EHB12-.Lsrc_COLDB3
	.uleb128 .Lsrc_EHE12-.Lsrc_EHB12
	.uleb128 0
	.uleb128 0
	.uleb128 .Lsrc_EHB13-.Lsrc_COLDB3
	.uleb128 .Lsrc_EHE13-.Lsrc_EHB13
	.uleb128 0
	.uleb128 0
.Lsrc_LSDACSEC4692:
	.byte	0x1
	.byte	0
	.align 4
	.long	0

.Lsrc_LSDATTC4692:
	.section	.text.unlikely
	.text
	.size	realm_rs_catch_all_with, .-realm_rs_catch_all_with
	.section	.text.unlikely
	.size	realm_rs_catch_all_with.cold, .-realm_rs_catch_all_with.cold
.Lsrc_COLDE3:
	.text
.Lsrc_HOTE3:
	.weak	_ZTSN5realm5_impl23UnsupportedSchemaChangeE
	.section	.rodata._ZTSN5realm5_impl23UnsupportedSchemaChangeE,"aG",@progbits,_ZTSN5realm5_impl23UnsupportedSchemaChangeE,comdat
	.align 32
	.type	_ZTSN5realm5_impl23UnsupportedSchemaChangeE, @object
	.size	_ZTSN5realm5_impl23UnsupportedSchemaChangeE, 40
_ZTSN5realm5_impl23UnsupportedSchemaChangeE:
	.string	"N5realm5_impl23UnsupportedSchemaChangeE"
	.weak	_ZTIN5realm5_impl23UnsupportedSchemaChangeE
	.section	.data.rel.ro._ZTIN5realm5_impl23UnsupportedSchemaChangeE,"awG",@progbits,_ZTIN5realm5_impl23UnsupportedSchemaChangeE,comdat
	.align 8
	.type	_ZTIN5realm5_impl23UnsupportedSchemaChangeE, @object
	.size	_ZTIN5realm5_impl23UnsupportedSchemaChangeE, 24
_ZTIN5realm5_impl23UnsupportedSchemaChangeE:
	.quad	_ZTVN10__cxxabiv120__si_class_type_infoE+16
	.quad	_ZTSN5realm5_impl23UnsupportedSchemaChangeE
	.quad	_ZTISt11logic_error
	.section	.data.rel.local.realm_rs_src_dwref,"aw",@progbits
	.align 8
.Lsrc_dwref._ZTIN5realm15FileAccessErrorE:
	.quad	_ZTIN5realm15FileAccessErrorE
	.section	.data.rel.local.realm_rs_src_dwref,"aw",@progbits
	.align 8
.Lsrc_dwref._ZTIN5realm5_impl23UnsupportedSchemaChangeE:
	.quad	_ZTIN5realm5_impl23UnsupportedSchemaChangeE
	.section	.data.rel.local.realm_rs_src_dwref,"aw",@progbits
	.align 8
.Lsrc_dwref._ZTISt9exception:
	.quad	_ZTISt9exception
	.section	.data.rel.local.realm_rs_src_dwref,"aw",@progbits
	.align 8
.Lsrc_dwref.__gxx_personality_v0:
	.quad	__gxx_personality_v0
	.text
