//! Vtables, typeinfo and non-virtual thunks for `Dictionary`,
//! `DictionaryLinkValues`, `ObjCollectionBase<CollectionBase>`, the
//! `_Sp_counted_deleter` owning a `DictionaryLinkValues`.
//!
//! `rtti.s` was generated from the oracle's dictionary.o.

core::arch::global_asm!(include_str!("rtti.s"), options(att_syntax));

core::arch::global_asm!(
    r#"
    .weak _ZTSSt19_Sp_make_shared_tag
    .weak _ZZNSt19_Sp_make_shared_tag5_S_tiEvE5__tag

    .macro REALM_RS_DICT_GOT name, sym
    .text
    .globl \name
    .type \name,@function
    .p2align 4
\name:
    movq \sym@GOTPCREL(%rip), %rax
    ret
    .endm

    REALM_RS_DICT_GOT realm_rs_dict_vt_cbi, _ZTVN5realm18CollectionBaseImplINS_14DictionaryBaseEEE
    REALM_RS_DICT_GOT realm_rs_dict_vt_dummy_parent, _ZTVN5realm11DummyParentE
    REALM_RS_DICT_GOT realm_rs_dict_vt_sp_inplace_dictionary, _ZTVSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE

    "#,
    options(att_syntax)
);

extern "C" {
    fn realm_rs_dict_vt_sp_inplace_dictionary() -> *const u8;
}

/// The vtable of the block that `make_shared<Dictionary>` allocates.
pub(super) fn sp_inplace_dictionary_vtable() -> *const u8 {
    // SAFETY: the function returns an address.
    unsafe { realm_rs_dict_vt_sp_inplace_dictionary() }
}
