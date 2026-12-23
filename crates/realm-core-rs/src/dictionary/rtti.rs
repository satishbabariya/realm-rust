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

use super::links::{dct_d0, dct_d1, dct_get_root_from_parent};

core::arch::global_asm!(include_str!("rtti.s"), options(att_syntax));

core::arch::global_asm!(
    r#"
    .weak _ZTVN5realm9BPlusTreeINS_10StringDataEEE
    .weak _ZTVN5realm9BPlusTreeINS_10StringDataEE8LeafNodeE
    .weak _ZTVN5realm9BPlusTreeIlEE
    .weak _ZTVN5realm9BPlusTreeIlE8LeafNodeE
    .weak _ZTVN5realm9BPlusTreeINS_5MixedEEE
    .weak _ZTVN5realm9BPlusTreeINS_5MixedEE8LeafNodeE
    .weak _ZTVN5realm14BPlusTreeMixedE
    .weak _ZTVN5realm18CollectionBaseImplINS_14DictionaryBaseEEE
    .weak _ZTVN5realm11DummyParentE
    .weak _ZTVSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE
    .weak _ZTVSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE
    .weak _ZTSSt19_Sp_make_shared_tag
    .weak _ZZNSt19_Sp_make_shared_tag5_S_tiEvE5__tag
    .weak _ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_5MixedEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m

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
    REALM_RS_DICT_GOT realm_rs_dict_vt_sp_inplace_lst_mixed, _ZTVSt23_Sp_counted_ptr_inplaceIN5realm3LstINS0_5MixedEEESaIvELN9__gnu_cxx12_Lock_policyE2EE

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

// The local `DictionaryClusterTree` vtable's entries.
#[export_name = "realm_rs_dict_dct_d1"]
unsafe extern "C-unwind" fn dct_d1_export(this: *mut u8) {
    dct_d1(this)
}
#[export_name = "realm_rs_dict_dct_d0"]
unsafe extern "C-unwind" fn dct_d0_export(this: *mut u8) {
    dct_d0(this)
}
#[export_name = "realm_rs_dict_dct_get_root"]
unsafe extern "C-unwind" fn dct_get_root_export(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    dct_get_root_from_parent(ret, this)
}

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVN5realm10DictionaryE"]
    static DICTIONARY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm20DictionaryLinkValuesE"]
    static DLV_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm17ObjCollectionBaseINS_14CollectionBaseEEE"]
    static OCB_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_DLV_VTABLE: [*const u8; 0];
    #[link_name = "_ZTSSt14default_deleteIN5realm20DictionaryLinkValuesEE"]
    static DEFAULT_DELETE_DLV_NAME: [u8; 0];
    fn realm_rs_dict_vt_sp_inplace_dictionary() -> *const u8;
    fn realm_rs_dict_vt_sp_inplace_lst_mixed() -> *const u8;
}

pub(super) fn dictionary_vtable() -> *const u8 {
    (&raw const DICTIONARY_VTABLE).cast()
}
pub(super) fn dlv_vtable() -> *const u8 {
    (&raw const DLV_VTABLE).cast()
}
pub(super) fn ocb_vtable() -> *const u8 {
    (&raw const OCB_VTABLE).cast()
}
pub(super) fn sp_deleter_dlv_vtable() -> *const u8 {
    (&raw const SP_DELETER_DLV_VTABLE).cast()
}
pub(super) fn default_delete_dlv_name() -> *const u8 {
    (&raw const DEFAULT_DELETE_DLV_NAME).cast()
}
pub(super) unsafe fn sp_inplace_dictionary_vtable() -> *const u8 {
    realm_rs_dict_vt_sp_inplace_dictionary()
}
pub(super) unsafe fn sp_inplace_lst_mixed_vtable() -> *const u8 {
    realm_rs_dict_vt_sp_inplace_lst_mixed()
}
