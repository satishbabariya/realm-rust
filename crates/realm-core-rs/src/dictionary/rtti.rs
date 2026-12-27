//! Vtables, typeinfo and non-virtual thunks for `Dictionary`,
//! `DictionaryLinkValues`, `ObjCollectionBase<CollectionBase>`, the
//! `_Sp_counted_deleter` owning a `DictionaryLinkValues`, and the local
//! `DictionaryClusterTree` of `migrate()`.
//!
//! `rtti.s` is generated from the oracle's dictionary.o relocations
//! (slot for slot). Entries that dictionary.o defines first but that later
//! linked members (list.o, obj.o, to_json.o) also define — the header-inline
//! `CollectionBaseImpl<DictionaryBase>` members and its typeinfo — are
//! `.weak` references: a weak undefined symbol never extracts an archive
//! member, so dictionary.o stays out of the link. They resolve only while one
//! of those units is unported (JOURNAL, unit 94).
//!
//! The vtable getters below follow the same rule: a vtable another linked
//! member also defines is read through the GOT of a `.weak` reference.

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

    REALM_RS_DICT_GOT realm_rs_dict_vt_bpt_string, _ZTVN5realm9BPlusTreeINS_10StringDataEEE
    REALM_RS_DICT_GOT realm_rs_dict_vt_bpt_string_leaf, _ZTVN5realm9BPlusTreeINS_10StringDataEE8LeafNodeE
    REALM_RS_DICT_GOT realm_rs_dict_vt_bpt_int, _ZTVN5realm9BPlusTreeIlEE
    REALM_RS_DICT_GOT realm_rs_dict_vt_bpt_int_leaf, _ZTVN5realm9BPlusTreeIlE8LeafNodeE
    REALM_RS_DICT_GOT realm_rs_dict_vt_bpt_mixed, _ZTVN5realm9BPlusTreeINS_5MixedEEE
    REALM_RS_DICT_GOT realm_rs_dict_vt_bpt_mixed_leaf, _ZTVN5realm9BPlusTreeINS_5MixedEE8LeafNodeE
    REALM_RS_DICT_GOT realm_rs_dict_vt_bptree_mixed, _ZTVN5realm14BPlusTreeMixedE
    REALM_RS_DICT_GOT realm_rs_dict_vt_cbi, _ZTVN5realm18CollectionBaseImplINS_14DictionaryBaseEEE
    REALM_RS_DICT_GOT realm_rs_dict_vt_dummy_parent, _ZTVN5realm11DummyParentE
    REALM_RS_DICT_GOT realm_rs_dict_vt_sp_inplace_dictionary, _ZTVSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE

    .text
    .globl realm_rs_dict_vt_cluster_tree
    .type realm_rs_dict_vt_cluster_tree,@function
    .p2align 4
realm_rs_dict_vt_cluster_tree:
    leaq realm_rs_dict_dct_vtable(%rip), %rax
    ret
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
