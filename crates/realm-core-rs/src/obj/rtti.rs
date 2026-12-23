//! Vtables and RTTI obj.cpp defines.
//!
//! * `BasicArrayNull<float>` / `BasicArrayNull<double>`: their first archive
//!   definers are cluster.o and obj.o, both ported, so the vtables, type info,
//!   destructors and the `get_any` override (with their `this`-adjusting
//!   thunks) are defined here. Their `BasicArray<T>` members come from query.o.
//! * The local `LinkTranslator` subclasses (`LinkNullifier`, `LinkReplacer`,
//!   `BacklinkTraverser`, `EmbeddedObjectLinkMigrator`): no virtual
//!   destructor, seven `on_*` slots after the RTTI header.

use super::*;

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}
const _: () = assert!(core::mem::size_of::<Slot>() == 8);

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm10BasicArrayIfEE"]
    static BASIC_ARRAY_F_TI: [*const u8; 0];
    #[link_name = "_ZTIN5realm10BasicArrayIdEE"]
    static BASIC_ARRAY_D_TI: [*const u8; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIfEE"]
    static BASIC_ARRAY_F_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIdEE"]
    static BASIC_ARRAY_D_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm14LinkTranslatorE"]
    static LINK_TRANSLATOR_TI: [*const u8; 0];

    #[link_name = "_ZNK5realm10BasicArrayIfE13calc_byte_lenEmm"]
    fn ba_f_calc_byte_len();
    #[link_name = "_ZNK5realm10BasicArrayIfE15calc_item_countEmm"]
    fn ba_f_calc_item_count();
    #[link_name = "_ZN5realm10BasicArrayIfE13init_from_refEm"]
    fn ba_f_init_from_ref();
    #[link_name = "_ZN5realm10BasicArrayIfE10set_parentEPNS_11ArrayParentEm"]
    fn ba_f_set_parent();
    #[link_name = "_ZThn56_N5realm10BasicArrayIfE13init_from_refEm"]
    fn ba_f_thn_init_from_ref();
    #[link_name = "_ZThn56_N5realm10BasicArrayIfE10set_parentEPNS_11ArrayParentEm"]
    fn ba_f_thn_set_parent();
    #[link_name = "_ZNK5realm10BasicArrayIdE13calc_byte_lenEmm"]
    fn ba_d_calc_byte_len();
    #[link_name = "_ZNK5realm10BasicArrayIdE15calc_item_countEmm"]
    fn ba_d_calc_item_count();
    #[link_name = "_ZN5realm10BasicArrayIdE13init_from_refEm"]
    fn ba_d_init_from_ref();
    #[link_name = "_ZN5realm10BasicArrayIdE10set_parentEPNS_11ArrayParentEm"]
    fn ba_d_set_parent();
    #[link_name = "_ZThn56_N5realm10BasicArrayIdE13init_from_refEm"]
    fn ba_d_thn_init_from_ref();
    #[link_name = "_ZThn56_N5realm10BasicArrayIdE10set_parentEPNS_11ArrayParentEm"]
    fn ba_d_thn_set_parent();
    #[link_name = "_ZNK5realm12ArrayPayload9need_specEv"]
    fn array_payload_need_spec();
    #[link_name = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm"]
    fn array_payload_set_spec();
}

// ---------------------------------------------------------------------------
// BasicArrayNull<T>
// ---------------------------------------------------------------------------

/// The `ArrayPayload` base sits at +56, after the `Node`.
const PAYLOAD: usize = 0x38;
const _: () = assert!(PAYLOAD == L::Node_SIZE);

#[export_name = "_ZTSN5realm14BasicArrayNullIfEE"]
pub static BAN_F_TS: [u8; 28] = *b"N5realm14BasicArrayNullIfEE\0";
#[export_name = "_ZTSN5realm14BasicArrayNullIdEE"]
pub static BAN_D_TS: [u8; 28] = *b"N5realm14BasicArrayNullIdEE\0";

#[export_name = "_ZTIN5realm14BasicArrayNullIfEE"]
pub static BAN_F_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(BAN_F_TS.as_ptr()),
    Slot((&raw const BASIC_ARRAY_F_TI).cast()),
];
#[export_name = "_ZTIN5realm14BasicArrayNullIdEE"]
pub static BAN_D_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(BAN_D_TS.as_ptr()),
    Slot((&raw const BASIC_ARRAY_D_TI).cast()),
];

#[export_name = "_ZTVN5realm14BasicArrayNullIfEE"]
pub static BAN_F_VTABLE: [Slot; 18] = [
    Slot(core::ptr::null()),
    Slot(BAN_F_TI.as_ptr().cast()),
    Slot(ban_f_d1 as *const u8),
    Slot(ban_f_d0 as *const u8),
    Slot(ba_f_calc_byte_len as *const u8),
    Slot(ba_f_calc_item_count as *const u8),
    Slot(ba_f_init_from_ref as *const u8),
    Slot(ba_f_set_parent as *const u8),
    Slot(ban_f_get_any as *const u8),
    Slot((-(PAYLOAD as isize)) as *const u8),
    Slot(BAN_F_TI.as_ptr().cast()),
    Slot(ban_f_thn_d1 as *const u8),
    Slot(ban_f_thn_d0 as *const u8),
    Slot(ba_f_thn_init_from_ref as *const u8),
    Slot(ba_f_thn_set_parent as *const u8),
    Slot(ban_f_thn_get_any as *const u8),
    Slot(array_payload_need_spec as *const u8),
    Slot(array_payload_set_spec as *const u8),
];
#[export_name = "_ZTVN5realm14BasicArrayNullIdEE"]
pub static BAN_D_VTABLE: [Slot; 18] = [
    Slot(core::ptr::null()),
    Slot(BAN_D_TI.as_ptr().cast()),
    Slot(ban_d_d1 as *const u8),
    Slot(ban_d_d0 as *const u8),
    Slot(ba_d_calc_byte_len as *const u8),
    Slot(ba_d_calc_item_count as *const u8),
    Slot(ba_d_init_from_ref as *const u8),
    Slot(ba_d_set_parent as *const u8),
    Slot(ban_d_get_any as *const u8),
    Slot((-(PAYLOAD as isize)) as *const u8),
    Slot(BAN_D_TI.as_ptr().cast()),
    Slot(ban_d_thn_d1 as *const u8),
    Slot(ban_d_thn_d0 as *const u8),
    Slot(ba_d_thn_init_from_ref as *const u8),
    Slot(ba_d_thn_set_parent as *const u8),
    Slot(ban_d_thn_get_any as *const u8),
    Slot(array_payload_need_spec as *const u8),
    Slot(array_payload_set_spec as *const u8),
];

/// `~BasicArrayNull()`: the `BasicArray<T>` vptrs, then `~ArrayPayload()`
/// (`Node` has a trivial destructor).
unsafe fn ban_destroy(this: *mut u8, base_vt: *const [*const u8; 0]) {
    let vt = base_vt.cast::<u8>();
    *fld::<*const u8>(this, 0) = vt.add(0x10);
    *fld::<*const u8>(this, PAYLOAD) = vt.add(0x58);
    crate::node::array_payload_d2(this.add(PAYLOAD));
}

macro_rules! ban_dtors {
    ($vt:expr, $d2:ident, $d1:ident, $d0:ident, $thn_d1:ident, $thn_d0:ident, $sd2:literal, $sd1:literal, $sd0:literal, $sthn1:literal, $sthn0:literal) => {
        #[export_name = $sd2]
        pub unsafe extern "C" fn $d2(this: *mut u8) {
            ban_destroy(this, &raw const $vt)
        }
        #[export_name = $sd1]
        pub unsafe extern "C" fn $d1(this: *mut u8) {
            ban_destroy(this, &raw const $vt)
        }
        #[export_name = $sd0]
        pub unsafe extern "C" fn $d0(this: *mut u8) {
            ban_destroy(this, &raw const $vt);
            crate::cxx::operator_delete(this, 0x40);
        }
        #[export_name = $sthn1]
        pub unsafe extern "C" fn $thn_d1(this: *mut u8) {
            ban_destroy(this.sub(PAYLOAD), &raw const $vt)
        }
        #[export_name = $sthn0]
        pub unsafe extern "C" fn $thn_d0(this: *mut u8) {
            $d0(this.sub(PAYLOAD))
        }
    };
}
ban_dtors!(
    BASIC_ARRAY_F_VTABLE,
    ban_f_d2,
    ban_f_d1,
    ban_f_d0,
    ban_f_thn_d1,
    ban_f_thn_d0,
    "_ZN5realm14BasicArrayNullIfED2Ev",
    "_ZN5realm14BasicArrayNullIfED1Ev",
    "_ZN5realm14BasicArrayNullIfED0Ev",
    "_ZThn56_N5realm14BasicArrayNullIfED1Ev",
    "_ZThn56_N5realm14BasicArrayNullIfED0Ev"
);
ban_dtors!(
    BASIC_ARRAY_D_VTABLE,
    ban_d_d2,
    ban_d_d1,
    ban_d_d0,
    ban_d_thn_d1,
    ban_d_thn_d0,
    "_ZN5realm14BasicArrayNullIdED2Ev",
    "_ZN5realm14BasicArrayNullIdED1Ev",
    "_ZN5realm14BasicArrayNullIdED0Ev",
    "_ZThn56_N5realm14BasicArrayNullIdED1Ev",
    "_ZThn56_N5realm14BasicArrayNullIdED0Ev"
);

/// `Mixed BasicArrayNull<float>::get_any(size_t ndx) const`: `Mixed(get(ndx))`;
/// the null case stores only the type.
#[export_name = "_ZNK5realm14BasicArrayNullIfE7get_anyEm"]
pub unsafe extern "C" fn ban_f_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    let data = *fld::<*const u32>(this, L::Array_m_data);
    let bits = *data.add(ndx);
    if is_null_float_bits(bits) {
        (*ret).m_type = MT_NULL;
    } else {
        *(&raw mut (*ret).w).cast::<u32>() = bits;
        (*ret).m_type = MT_FLOAT;
    }
    ret
}
#[export_name = "_ZThn56_NK5realm14BasicArrayNullIfE7get_anyEm"]
pub unsafe extern "C" fn ban_f_thn_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    ban_f_get_any(ret, this.sub(PAYLOAD), ndx)
}
/// `Mixed BasicArrayNull<double>::get_any(size_t ndx) const`
#[export_name = "_ZNK5realm14BasicArrayNullIdE7get_anyEm"]
pub unsafe extern "C" fn ban_d_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    let data = *fld::<*const u64>(this, L::Array_m_data);
    let bits = *data.add(ndx);
    if is_null_double_bits(bits) {
        (*ret).m_type = MT_NULL;
    } else {
        (*ret).w[0] = bits;
        (*ret).m_type = MT_DOUBLE;
    }
    ret
}
#[export_name = "_ZThn56_NK5realm14BasicArrayNullIdE7get_anyEm"]
pub unsafe extern "C" fn ban_d_thn_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    ban_d_get_any(ret, this.sub(PAYLOAD), ndx)
}

// ---------------------------------------------------------------------------
// Local LinkTranslator subclasses
// ---------------------------------------------------------------------------

macro_rules! translator_rtti {
    ($ts:ident, $ti:ident, $vt:ident, $name:literal, $n:literal, [$($f:path),* $(,)?]) => {
        static $ts: [u8; $n] = *$name;
        static $ti: [Slot; 3] = [
            Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
            Slot($ts.as_ptr()),
            Slot((&raw const LINK_TRANSLATOR_TI).cast()),
        ];
        pub(crate) static $vt: [Slot; 9] = [
            Slot(core::ptr::null()),
            Slot($ti.as_ptr().cast()),
            $(Slot($f as *const u8)),*
        ];
    };
}

translator_rtti!(
    LINK_NULLIFIER_TS,
    LINK_NULLIFIER_TI,
    LINK_NULLIFIER_VTABLE,
    b"*ZNO5realm3Obj12nullify_linkENS_6ColKeyENS_7ObjLinkEE13LinkNullifier\0",
    69,
    [
        backlinks::ln_on_list_of_links,
        backlinks::ln_on_list_of_mixed,
        backlinks::ln_on_set_of_links,
        backlinks::ln_on_set_of_mixed,
        backlinks::ln_on_dictionary,
        backlinks::ln_on_link_property,
        backlinks::ln_on_mixed_property,
    ]
);

translator_rtti!(
    LINK_REPLACER_TS,
    LINK_REPLACER_TI,
    LINK_REPLACER_VTABLE,
    b"*ZN5realm3Obj23assign_pk_and_backlinksERS0_E12LinkReplacer\0",
    59,
    [
        backlinks::lr_on_list_of_links,
        backlinks::lr_on_list_of_mixed,
        backlinks::lr_on_set_of_links,
        backlinks::lr_on_set_of_mixed,
        backlinks::lr_on_dictionary,
        backlinks::lr_on_link_property,
        backlinks::lr_on_mixed_property,
    ]
);

translator_rtti!(
    EMBEDDED_MIGRATOR_TS,
    EMBEDDED_MIGRATOR_TI,
    EMBEDDED_MIGRATOR_VTABLE,
    b"N5realm26EmbeddedObjectLinkMigratorE\0",
    37,
    [
        backlinks::em_on_list_of_links,
        backlinks::em_on_list_of_mixed,
        backlinks::em_on_set_of_links,
        backlinks::em_on_set_of_mixed,
        backlinks::em_on_dictionary,
        backlinks::em_on_link_property,
        backlinks::em_on_mixed_property,
    ]
);

translator_rtti!(
    BACKLINK_TRAVERSER_TS,
    BACKLINK_TRAVERSER_TI,
    BACKLINK_TRAVERSER_VTABLE,
    b"*ZNK5realm3Obj13traverse_pathENS_4util11FunctionRefIFvRKS0_NS_6ColKeyENS_5MixedEEEENS2_IFvmEEEmE17BacklinkTraverser\0",
    116,
    [
        path::bt_on_list_of_links,
        path::bt_on_list_of_mixed,
        path::bt_on_set_of_links,
        path::bt_on_set_of_mixed,
        path::bt_on_dictionary,
        path::bt_on_link_property,
        path::bt_on_mixed_property,
    ]
);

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
