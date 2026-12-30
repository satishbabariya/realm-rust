	.text
	.section	.text.unlikely,"ax",@progbits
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
.Lsrc_dwref.__gxx_personality_v0:
	.quad	__gxx_personality_v0
	.text
