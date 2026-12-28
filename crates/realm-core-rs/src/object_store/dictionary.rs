//! Port of `object-store/dictionary.cpp`: `object_store::Dictionary`, the
//! object-store accessor for a dictionary property, and
//! `DictionaryChangeSet`, the key-based change set its key-based
//! notification callbacks receive.
//!
//! `object_store::Dictionary` adds no fields to `object_store::Collection`
//! (0x50 bytes); `dict()` is the core `realm::Dictionary` that `m_coll_base`
//! points at (offset 0 of the `CollectionBase` object). The members forward
//! to the core dictionary, which is ported in `crate::dictionary`.
//!
//! The file's two anonymous classes are mirrored with their control blocks:
//!
//! * `DictionaryKeyAdapter` (`get_keys()`): a `CollectionBase` over the keys
//!   of a `shared_ptr<realm::Dictionary>`; `Results` sees it through the
//!   `CollectionBase` vtable. Built by `make_shared` (one 0x28 block) and,
//!   for `clone_collection()`, by `make_unique` converted to a `shared_ptr`
//!   (a 0x18 object plus a `_Sp_counted_deleter` block).
//! * `NotificationHandler` (`add_key_based_notification_callback()`),
//!   wrapped in `CollectionChangeCallback::Impl<NotificationHandler>` by
//!   `make_shared` (one 0x48 block): it turns index-based change sets into
//!   key-based ones, reading deleted keys from a dictionary in a duplicate of
//!   the previous read transaction, which it then advances.
//!
//! Their vtables and typeinfo are local in the oracle object; they are
//! hand-written below (`realm_rs_osdict_*`) slot for slot. The vtable,
//! typeinfo and name of `object_store::Dictionary` itself are copied from the
//! oracle object in `dictionary_rtti.s`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use super::collection::{
    cb_get_col_key, cb_get_obj, coll, collection_record_audit_read_mixed, collection_record_audit_read_obj, f,
    set_vptr, verify_attached, verify_in_transaction, COLL,
};
use super::index_set::{for_each_index, RawVec, Set as IndexSet};
use super::object::{sp_copy, OptKeyPathsRepr, SpTemp};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::cxx::{operator_delete, operator_new};
use crate::db::{sp_add_ref, sp_release};
use crate::dictionary::{exports as core_exports, Dictionary};
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::SharedPtr;
use crate::types::OptMixed;
use crate::table_ref::TableRefRepr;
use crate::object_store::shared_realm::transaction as realm_transaction;
use crate::transaction::duplicate as transaction_duplicate;
use crate::transaction::Transaction;
use crate::transaction::import::import_copy_of_collection as transaction_import_copy_of;
use crate::obj::get_target_table as obj_get_target_table;

core::arch::global_asm!(include_str!("dictionary_rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `PropertyType::Dictionary`, the type of a default-constructed `Dictionary`.
const PROPERTY_TYPE_DICTIONARY: u32 = 0x200;
/// `Mixed::m_type` of a string (`type_String + 1`).
const MIXED_STRING: u32 = 3;
/// `CollectionType::List`.
const COLLECTION_TYPE_LIST: u32 = 19;

/// `realm::Dictionary`: the owner `Obj` (`m_obj_mem`, `get_obj()`), whose
/// `TableRef` comes first, and the column key (`get_col_key()`).
const DICT_OBJ: usize = 0x30;
const _: () = assert!(L::Obj_SIZE == 0x40);

/// `Transaction::m_read_lock`: `{version, reader index}` = the `VersionID`
/// of `get_version_of_current_transaction()`.
const TRANSACTION_READ_LOCK: usize = 0x220;

/// `CollectionChangeSet`: four `IndexSet`s, then the two flags read here.
const CCS_DELETIONS: usize = 0x00;
const CCS_INSERTIONS: usize = 0x18;
const CCS_MODIFICATIONS: usize = 0x30;
const CCS_MODIFICATIONS_NEW: usize = 0x48;
const CCS_ROOT_WAS_DELETED: usize = 0x78;
const CCS_WAS_CLEARED: usize = 0x79;

/// `UniqueFunction` callable vtable slots: destructor (deleting), `call()`.
const UF_D0: usize = 1;
const UF_CALL: usize = 2;

/// `DictionaryKeyAdapter`: vptr + `shared_ptr<realm::Dictionary>`.
const DKA_SIZE: usize = 0x18;
const DKA_DICT: usize = 0x08;
/// `_Sp_counted_ptr_inplace<DictionaryKeyAdapter>`: counts, then the object.
const DKA_INPLACE_BLOCK: usize = 0x28;
/// `_Sp_counted_deleter<DictionaryKeyAdapter*, default_delete<...>>`.
const DKA_DELETER_BLOCK: usize = 0x18;
/// `CollectionChangeCallback::Impl<NotificationHandler>`: vptr + handler.
const IMPL_SIZE: usize = 0x38;
/// `_Sp_counted_ptr_inplace<Impl<NotificationHandler>>`.
const IMPL_BLOCK: usize = 0x48;
/// Both counts one.
const SP_COUNTS_ONE: u64 = 0x1_0000_0001;

const _: () = assert!(DKA_INPLACE_BLOCK == 0x10 + DKA_SIZE && IMPL_BLOCK == 0x10 + IMPL_SIZE);

// ---------------------------------------------------------------------------
// External symbols
// ---------------------------------------------------------------------------

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}
extern "C" {
    fn strcmp(a: *const u8, b: *const u8) -> i32;

    #[link_name = "_ZTVN5realm12object_store10DictionaryE"]
    static VT_DICTIONARY: u8;
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static VT_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm10DictionaryE"]
    static TI_DICTIONARY: u8;

    static realm_rs_osdict_vt_dka: u8;
    static realm_rs_osdict_vt_impl: u8;
    static realm_rs_osdict_vt_sp_dka_deleter: u8;
    static realm_rs_osdict_vt_sp_dka_inplace: u8;
    static realm_rs_osdict_vt_sp_impl_inplace: u8;
    static realm_rs_osdict_ts_default_delete_dka: u8;
}

static DICTIONARY_CPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/dictionary.cpp\0").as_bytes();

// Local vtables and typeinfo of the anonymous classes and their control
// blocks, slot for slot as in the oracle. Shared typeinfo the crate does not
// define and the
// `CollectionBase` defaults the oracle object also defines weakly stay weak
// references, so they never pull that object into a link.
core::arch::global_asm!(
    r#"
    .weak _ZNK5realm10Collection7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE
    .weak _ZN5realm10Collection17insert_collectionERKNS_11PathElementENS_14CollectionTypeE
    .weak _ZN5realm10Collection14set_collectionERKNS_11PathElementENS_14CollectionTypeE
    .weak _ZNK5realm14CollectionBase16get_path_elementEm
    .weak _ZNK5realm14CollectionBase17clone_as_obj_listEv
    .weak _ZNK5realm14CollectionBase11is_attachedEv
    .weak _ZNK5realm14CollectionBase13get_owner_keyEv
    .weak _ZNK5realm14CollectionBase15translate_indexEm
    .weak _ZNK5realm14CollectionBase14get_dictionaryERKNS_11PathElementE
    .weak _ZNK5realm14CollectionBase8get_listERKNS_11PathElementE

    .section .rodata.realm_rs_osdict_names,"a"
    .p2align 4
    .globl realm_rs_osdict_ts_default_delete_dka
    .hidden realm_rs_osdict_ts_default_delete_dka
realm_rs_osdict_ts_default_delete_dka:
    .asciz "*St14default_deleteIN5realm12_GLOBAL__N_120DictionaryKeyAdapterEE"
    .p2align 4
realm_rs_osdict_ts_dka:
    .asciz "*N5realm12_GLOBAL__N_120DictionaryKeyAdapterE"
    .p2align 4
realm_rs_osdict_ts_impl:
    .asciz "*N5realm24CollectionChangeCallback4ImplINS_12object_store12_GLOBAL__N_119NotificationHandlerEEE"
    .p2align 4
realm_rs_osdict_ts_sp_dka_deleter:
    .asciz "*St19_Sp_counted_deleterIPN5realm12_GLOBAL__N_120DictionaryKeyAdapterESt14default_deleteIS2_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"
    .p2align 4
realm_rs_osdict_ts_sp_dka_inplace:
    .asciz "*St23_Sp_counted_ptr_inplaceIN5realm12_GLOBAL__N_120DictionaryKeyAdapterESaIvELN9__gnu_cxx12_Lock_policyE2EE"
    .p2align 4
realm_rs_osdict_ts_sp_impl_inplace:
    .asciz "*St23_Sp_counted_ptr_inplaceIN5realm24CollectionChangeCallback4ImplINS0_12object_store12_GLOBAL__N_119NotificationHandlerEEESaIvELN9__gnu_cxx12_Lock_policyE2EE"

    .section .data.rel.ro.realm_rs_osdict_rtti,"aw"
    .p2align 3
realm_rs_osdict_ti_dka:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_osdict_ts_dka
    .quad _ZTIN5realm14CollectionBaseE
realm_rs_osdict_ti_impl:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_osdict_ts_impl
    .quad _ZTIN5realm24CollectionChangeCallback4BaseE
realm_rs_osdict_ti_sp_dka_deleter:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_osdict_ts_sp_dka_deleter
    .quad _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE
realm_rs_osdict_ti_sp_dka_inplace:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_osdict_ts_sp_dka_inplace
    .quad _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE
realm_rs_osdict_ti_sp_impl_inplace:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_osdict_ts_sp_impl_inplace
    .quad _ZTISt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE

    .globl realm_rs_osdict_vt_dka
    .hidden realm_rs_osdict_vt_dka
realm_rs_osdict_vt_dka:
    .quad 0
    .quad realm_rs_osdict_ti_dka
    .quad realm_rs_osdict_dka_d1
    .quad realm_rs_osdict_dka_d0
    .quad realm_rs_osdict_dka_size
    .quad realm_rs_osdict_dka_get_any
    .quad _ZNK5realm10Collection7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE
    .quad realm_rs_osdict_dka_get_collection_type
    .quad _ZN5realm10Collection17insert_collectionERKNS_11PathElementENS_14CollectionTypeE
    .quad _ZN5realm10Collection14set_collectionERKNS_11PathElementENS_14CollectionTypeE
    .quad realm_rs_osdict_dka_get_path
    .quad realm_rs_osdict_dka_get_short_path
    .quad realm_rs_osdict_dka_get_stable_path
    .quad realm_rs_osdict_dka_is_null
    .quad realm_rs_osdict_dka_clear
    .quad realm_rs_osdict_dka_min
    .quad realm_rs_osdict_dka_max
    .quad realm_rs_osdict_dka_sum
    .quad realm_rs_osdict_dka_avg
    .quad realm_rs_osdict_dka_clone_collection
    .quad realm_rs_osdict_dka_sort
    .quad realm_rs_osdict_dka_distinct
    .quad realm_rs_osdict_dka_find_any
    .quad realm_rs_osdict_dka_get_obj
    .quad realm_rs_osdict_dka_get_col_key
    .quad _ZNK5realm14CollectionBase16get_path_elementEm
    .quad _ZNK5realm14CollectionBase17clone_as_obj_listEv
    .quad realm_rs_osdict_dka_has_changed
    .quad _ZNK5realm14CollectionBase11is_attachedEv
    .quad _ZNK5realm14CollectionBase13get_owner_keyEv
    .quad _ZNK5realm14CollectionBase15translate_indexEm
    .quad _ZNK5realm14CollectionBase14get_dictionaryERKNS_11PathElementE
    .quad _ZNK5realm14CollectionBase8get_listERKNS_11PathElementE
    .quad realm_rs_osdict_dka_set_owner_obj
    .quad realm_rs_osdict_dka_set_owner_parent

    .globl realm_rs_osdict_vt_impl
    .hidden realm_rs_osdict_vt_impl
realm_rs_osdict_vt_impl:
    .quad 0
    .quad realm_rs_osdict_ti_impl
    .quad realm_rs_osdict_impl_d1
    .quad realm_rs_osdict_impl_d0
    .quad realm_rs_osdict_nop
    .quad realm_rs_osdict_impl_after

    .globl realm_rs_osdict_vt_sp_dka_deleter
    .hidden realm_rs_osdict_vt_sp_dka_deleter
realm_rs_osdict_vt_sp_dka_deleter:
    .quad 0
    .quad realm_rs_osdict_ti_sp_dka_deleter
    .quad realm_rs_osdict_nop
    .quad realm_rs_osdict_sp_dka_deleter_free
    .quad realm_rs_osdict_sp_dka_deleter_dispose
    .quad realm_rs_osdict_sp_dka_deleter_free
    .quad realm_rs_osdict_sp_dka_deleter_get_deleter

    .globl realm_rs_osdict_vt_sp_dka_inplace
    .hidden realm_rs_osdict_vt_sp_dka_inplace
realm_rs_osdict_vt_sp_dka_inplace:
    .quad 0
    .quad realm_rs_osdict_ti_sp_dka_inplace
    .quad realm_rs_osdict_nop
    .quad realm_rs_osdict_sp_dka_inplace_free
    .quad realm_rs_osdict_sp_dka_inplace_dispose
    .quad realm_rs_osdict_sp_dka_inplace_free
    .quad realm_rs_osdict_sp_inplace_get_deleter

    .globl realm_rs_osdict_vt_sp_impl_inplace
    .hidden realm_rs_osdict_vt_sp_impl_inplace
realm_rs_osdict_vt_sp_impl_inplace:
    .quad 0
    .quad realm_rs_osdict_ti_sp_impl_inplace
    .quad realm_rs_osdict_nop
    .quad realm_rs_osdict_sp_impl_inplace_free
    .quad realm_rs_osdict_sp_impl_inplace_dispose
    .quad realm_rs_osdict_sp_impl_inplace_free
    .quad realm_rs_osdict_sp_inplace_get_deleter
    .text
"#,
    options(att_syntax)
);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// `dict()`: the core dictionary.
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`.
#[inline]
unsafe fn dict<'a>(this: *const u8) -> &'a Dictionary {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Dictionary::from_ptr(coll(this))
    }
}

/// `Mixed(StringData)`: a string, or null for a null `StringData`.
#[inline]
fn m_str(key: StringData) -> Mixed {
    if key.data.is_null() {
        Mixed { m_type: 0, _pad: 0, w: [0; 2] }
    } else {
        Mixed { m_type: MIXED_STRING, _pad: 0, w: [key.data as u64, key.size as u64] }
    }
}

/// A `Mixed` result buffer (the core functions write only what they set).
#[inline]
fn m_null() -> Mixed {
    Mixed { m_type: 0, _pad: 0, w: [0; 2] }
}

/// `std::shared_ptr` release of a control block pointer word.
///
/// # Safety
///
/// `ctrl` is 0 or a `shared_ptr` control block this caller holds a reference to, which it gives up.
#[inline]
unsafe fn release(ctrl: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if ctrl != 0 {
            sp_release(ctrl as *mut u8);
        }
    }
}

/// `std::dynamic_pointer_cast<realm::Dictionary>(sp)` of a `shared_ptr<CollectionBase>`
/// that stays owned by `sp`: the cast pointer with a new reference, or null.
///
/// # Safety
///
/// `sp` points to a live `shared_ptr<CollectionBase>`.
unsafe fn dynamic_dict_copy(sp: *const [usize; 2]) -> [usize; 2] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *sp;
        if p != 0 {
            let cast = __dynamic_cast(p as *const u8, &raw const TI_COLLECTION_BASE, &raw const TI_DICTIONARY, 0);
            if !cast.is_null() {
                if c != 0 {
                    sp_add_ref(c as *mut u8);
                }
                return [cast as usize, c];
            }
        }
        [0, 0]
    }
}

/// `Dictionary(...)`'s vptr (`set_vptr` adds the 16-byte offset itself).
///
/// # Safety
///
/// `this` points to `object_store::Dictionary` storage whose base is built.
#[inline]
unsafe fn set_dictionary_vptr(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, &raw const VT_DICTIONARY);
    }
}

// ---------------------------------------------------------------------------
// Destruction and the virtual members
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `object_store::Dictionary`. It is not used again.
#[export_name = "_ZN5realm12object_store10DictionaryD2Ev"]
pub unsafe extern "C-unwind" fn dictionary_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_dictionary_vptr(this);
        super::collection::collection_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`. It is not used again.
#[export_name = "_ZN5realm12object_store10DictionaryD1Ev"]
pub unsafe extern "C-unwind" fn dictionary_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dictionary_d2(this)
    }
}
/// # Safety
///
/// `this` points to a heap `object_store::Dictionary`, not used again.
#[export_name = "_ZN5realm12object_store10DictionaryD0Ev"]
pub unsafe extern "C-unwind" fn dictionary_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dictionary_d2(this);
        operator_delete(this, super::collection::COLLECTION_SIZE);
    }
}

/// `const char* type_name() const noexcept` (inline in the header).
#[export_name = "_ZNK5realm12object_store10Dictionary9type_nameEv"]
pub extern "C" fn dictionary_type_name(_this: *const u8) -> *const u8 {
    c"Dictionary".as_ptr().cast()
}

/// `Mixed get_any(size_t ndx) const final`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary7get_anyEm"]
pub unsafe extern "C-unwind" fn dictionary_get_any_ndx(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        ret.write(dict(this).get_any(ndx));
        collection_record_audit_read_mixed(this, ret.cast());
        ret
    }
}

/// `size_t find_any(Mixed value) const final`
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary8find_anyENS_5MixedE"]
pub unsafe extern "C-unwind" fn dictionary_find_any(this: *const u8, value: Mixed) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dict(this).find_first(value).unwrap_or(usize::MAX)
    }
}

// ---------------------------------------------------------------------------
// Comparison
// ---------------------------------------------------------------------------

/// `bool operator==(const Dictionary&) const noexcept`: the core
/// `CollectionBase::operator==` (same table, owner key and column).
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`. `rgt` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10DictionaryeqERKS1_"]
pub unsafe extern "C-unwind" fn dictionary_eq(this: *const u8, rgt: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (l, r) = (dict(this).as_ptr(), dict(rgt).as_ptr());
        let ro = cb_get_obj(r);
        let (r_table, r_ver) = (*(ro as *const usize), *(ro.add(8) as *const u64));
        let lo = cb_get_obj(l);
        if *(lo.add(8) as *const u64) != r_ver || *(lo as *const usize) != r_table {
            return false;
        }
        let r_key = *(cb_get_obj(r).add(0x10) as *const i64);
        if *(cb_get_obj(l).add(0x10) as *const i64) != r_key {
            return false;
        }
        let r_col = cb_get_col_key(r);
        cb_get_col_key(l) == r_col
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Dictionary`. `rgt` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10DictionaryneERKS1_"]
pub unsafe extern "C-unwind" fn dictionary_ne(this: *const u8, rgt: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        !dictionary_eq(this, rgt)
    }
}

// ---------------------------------------------------------------------------
// Modification
// ---------------------------------------------------------------------------

/// `Obj insert_embedded(StringData key)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZN5realm12object_store10Dictionary15insert_embeddedENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_insert_embedded(ret: *mut u8, this: *mut u8, key: StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ret.cast::<Obj>().write(dict(this).create_and_insert(m_str(key)));
        ret
    }
}

/// `std::pair<size_t, bool>`, returned in `rax:rdx`.
#[repr(C)]
pub struct IndexInserted {
    pub index: usize,
    pub inserted: u64,
}
const _: () = assert!(core::mem::size_of::<IndexInserted>() == 16);

/// `std::pair<size_t, bool> insert_any(StringData key, Mixed value)`
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZN5realm12object_store10Dictionary10insert_anyENS_10StringDataENS_5MixedE"]
pub unsafe extern "C-unwind" fn dictionary_insert_any(this: *mut u8, key: StringData, value: Mixed) -> IndexInserted {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (index, inserted) = dict(this).insert(m_str(key), value);
        IndexInserted { index, inserted: inserted.into() }
    }
}

/// `void erase(StringData key)`
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZN5realm12object_store10Dictionary5eraseENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_erase(this: *mut u8, key: StringData) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        dict(this).erase(m_str(key))
    }
}

/// `bool try_erase(StringData key)`
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZN5realm12object_store10Dictionary9try_eraseENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_try_erase(this: *mut u8, key: StringData) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        dict(this).try_erase(m_str(key))
    }
}

/// `void remove_all()`
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZN5realm12object_store10Dictionary10remove_allEv"]
pub unsafe extern "C-unwind" fn dictionary_remove_all(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        dict(this).clear()
    }
}

// ---------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------

/// `Obj get_object(StringData key)`: the core lookup, then the audit read.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZN5realm12object_store10Dictionary10get_objectENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_get_object(ret: *mut u8, this: *mut u8, key: StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ret.cast::<Obj>().write(dict(this).get_object(&m_str(key)));
        collection_record_audit_read_obj(this, ret);
        ret
    }
}

/// `Obj get_object(StringData key) const` (private; `get<Obj>`):
/// `dict().get_target_table()->get_object(dict().get(key).get<ObjKey>())`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary10get_objectENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_get_object_const(ret: *mut u8, this: *const u8, key: StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let d = dict(this);
        let v = d.get(&m_str(key));
        let k = v.w[0] as i64;
        let obj = cb_get_obj(d.as_ptr());
        let col = cb_get_col_key(d.as_ptr());
        let target = obj_get_target_table(obj.cast(), col);
        let t = crate::table_ref::table_ref_arrow(&target);
        ret.cast::<Obj>().write(Table::from_ptr(t).clusters.get(k));
        ret
    }
}

/// `Mixed get_any(StringData key)`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZN5realm12object_store10Dictionary7get_anyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_get_any_key(ret: *mut Mixed, this: *mut u8, key: StringData) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ret.write(dict(this).get(&m_str(key)));
        collection_record_audit_read_mixed(this, ret.cast());
        ret
    }
}

/// `util::Optional<Mixed> try_get_any(StringData key) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary11try_get_anyENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_try_get_any(
    ret: *mut OptMixed,
    this: *const u8,
    key: StringData,
) -> *mut OptMixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ret.write(dict(this).try_get(&m_str(key)).into());
        if (*ret).engaged {
            collection_record_audit_read_mixed(this, ret.cast());
        }
        ret
    }
}

/// `std::pair<StringData, Mixed>`
#[repr(C)]
pub struct StringMixed {
    pub key: StringData,
    pub value: Mixed,
}
const _: () = assert!(core::mem::size_of::<StringMixed>() == 40);

/// `std::pair<StringData, Mixed> get_pair(size_t ndx) const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary8get_pairEm"]
pub unsafe extern "C-unwind" fn dictionary_get_pair(ret: *mut StringMixed, this: *const u8, ndx: usize) -> *mut StringMixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let pair = <[Mixed; 2]>::from(dict(this).get_pair(ndx));
        collection_record_audit_read_mixed(this, (&raw const pair[1]).cast());
        // key.get_string(): the string, or a null StringData for a null key.
        let key = if pair[0].m_type == 0 {
            StringData { data: core::ptr::null(), size: 0 }
        } else {
            StringData { data: pair[0].w[0] as *const u8, size: pair[0].w[1] as usize }
        };
        ret.write(StringMixed { key, value: pair[1] });
        ret
    }
}

/// `bool contains(StringData key) const`
///
/// # Safety
///
/// `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary8containsENS_10StringDataE"]
pub unsafe extern "C-unwind" fn dictionary_contains(this: *const u8, key: StringData) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dict(this).find_key(&m_str(key)).is_some()
    }
}

/// `Iterator begin() const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary5beginEv"]
pub unsafe extern "C-unwind" fn dictionary_begin(ret: *mut core_exports::Iter, this: *const u8) -> *mut core_exports::Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ret.write(core_exports::Iter::begin(dict(this)));
        ret
    }
}

/// `Iterator end() const`
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary3endEv"]
pub unsafe extern "C-unwind" fn dictionary_end(ret: *mut core_exports::Iter, this: *const u8) -> *mut core_exports::Iter {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ret.write(core_exports::Iter::end(dict(this)));
        ret
    }
}

// ---------------------------------------------------------------------------
// Results and freezing
// ---------------------------------------------------------------------------

/// `Results snapshot() const`: `as_results().snapshot()`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary8snapshotEv"]
pub unsafe extern "C-unwind" fn dictionary_snapshot(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_snapshot(ret, this)
    }
}

/// `Results get_values() const`: `as_results()`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary10get_valuesEv"]
pub unsafe extern "C-unwind" fn dictionary_get_values(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        super::collection::collection_as_results(ret, this)
    }
}

/// `Results get_keys() const`: a `Results` over a `DictionaryKeyAdapter`
/// (`make_shared`) of `dynamic_pointer_cast<realm::Dictionary>(m_coll_base)`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Dictionary`.
#[export_name = "_ZNK5realm12object_store10Dictionary8get_keysEv"]
pub unsafe extern "C-unwind" fn dictionary_get_keys(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        super::collection::results_over(ret, this, |c| {
            let mut d = SpTemp(dynamic_dict_copy(f(this, COLL)));
            let block = operator_new(DKA_INPLACE_BLOCK);
            *(block as *mut *const u8) = (&raw const realm_rs_osdict_vt_sp_dka_inplace).add(16);
            *(block.add(8) as *mut u64) = SP_COUNTS_ONE;
            let obj = block.add(0x10);
            *(obj as *mut *const u8) = (&raw const realm_rs_osdict_vt_dka).add(16);
            *(obj.add(DKA_DICT) as *mut [usize; 2]) = core::mem::replace(&mut d.0, [0, 0]);
            *c = [obj as usize, block as usize];
        })
    }
}

/// `Dictionary freeze(const std::shared_ptr<Realm>&) const`: a `Dictionary`
/// over the frozen realm's copy of the collection, or `Dictionary{}`.
///
/// # Safety
///
/// `ret` is storage for an `object_store::Dictionary`. `this` points to a live `object_store::Dictionary`. `frozen_realm` points to a live `shared_ptr<Realm>`.
#[export_name = "_ZNK5realm12object_store10Dictionary6freezeERKSt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn dictionary_freeze(ret: *mut u8, this: *const u8, frozen_realm: *const [usize; 2]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tr = realm_transaction((*frozen_realm)[0] as *mut u8);
        let mut frozen = SpTemp([0, 0]);
        transaction_import_copy_of((&raw mut frozen.0).cast(), tr, dict(this).as_ptr());
        if frozen.0[0] != 0 {
            let mut r = SpTemp([0, 0]);
            sp_copy(&mut r.0, frozen_realm);
            let mut c = SpTemp(core::mem::replace(&mut frozen.0, [0, 0]));
            super::collection::collection_c1_ptr(ret, &mut r.0, &mut c.0);
            set_dictionary_vptr(ret);
        } else {
            super::collection::collection_c1_type(ret, PROPERTY_TYPE_DICTIONARY);
            set_dictionary_vptr(ret);
        }
        ret
    }
}

// ---------------------------------------------------------------------------
// DictionaryKeyAdapter
// ---------------------------------------------------------------------------

/// The adapter's `shared_ptr<realm::Dictionary>` pointer.
///
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[inline]
unsafe fn dka_dict<'a>(this: *const u8) -> &'a Dictionary {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Dictionary::from_ptr(*(this.add(DKA_DICT) as *const *mut u8))
    }
}

/// `~DictionaryKeyAdapter()`: release the dictionary, then the
/// `CollectionBase` / `Collection` bases.
///
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`, not used again.
unsafe fn dka_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = (&raw const realm_rs_osdict_vt_dka).add(16);
        release(*(this.add(DKA_DICT + 8) as *const usize));
        *(this as *mut *const u8) = (&raw const VT_COLLECTION_BASE).add(16);
        crate::collection::collection_d2(this);
    }
}

#[no_mangle]
pub extern "C" fn realm_rs_osdict_nop(_this: *mut u8) {}

/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`. It is not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a heap `DictionaryKeyAdapter`, not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_destroy(this);
        operator_delete(this, DKA_SIZE);
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_size(this: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_dict(this).len()
    }
}
/// `get_any(ndx)` answers the key.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ret.write(dka_dict(this).get_key(ndx));
        ret
    }
}
#[no_mangle]
pub extern "C" fn realm_rs_osdict_dka_get_collection_type(_this: *const u8) -> u32 {
    COLLECTION_TYPE_LIST
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_get_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // `noexcept final` upstream: an escaping exception terminates.
        crate::cxx::noexcept(|| ret.cast::<FullPath>().write(dka_dict(this).base().path()));
        ret
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_get_short_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // `noexcept final` upstream: an escaping exception terminates.
        crate::cxx::noexcept(|| ret.cast::<Path>().write(dka_dict(this).base().short_path()));
        ret
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_get_stable_path(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // `noexcept final` upstream: an escaping exception terminates.
        crate::cxx::noexcept(|| ret.cast::<LocalVec<u64>>().write(dka_dict(this).base().stable_path()));
        ret
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_is_null(this: *const u8, ndx: usize) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_dict(this).get_any(ndx).is_null()
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_clear(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_dict(this).clear()
    }
}

/// `min`/`max`/`sum`/`avg`: `REALM_TERMINATE("not implemented")` (only
/// string keys are supported, so `Results` never gets here).
fn dka_not_implemented(line: i64) -> ! {
    let mut none = [0usize; 2];
    // SAFETY: both strings are NUL-terminated statics; `none` is an empty
    // argument list.
    unsafe { crate::terminate::terminate(c"not implemented".as_ptr().cast(), DICTIONARY_CPP.as_ptr(), line, &mut none) }
}
#[no_mangle]
pub extern "C-unwind" fn realm_rs_osdict_dka_min(_ret: *mut u8, _this: *const u8, _ndx: *mut usize) -> *mut u8 {
    dka_not_implemented(112)
}
#[no_mangle]
pub extern "C-unwind" fn realm_rs_osdict_dka_max(_ret: *mut u8, _this: *const u8, _ndx: *mut usize) -> *mut u8 {
    dka_not_implemented(116)
}
#[no_mangle]
pub extern "C-unwind" fn realm_rs_osdict_dka_sum(_ret: *mut u8, _this: *const u8, _ndx: *mut usize) -> *mut u8 {
    dka_not_implemented(120)
}
#[no_mangle]
pub extern "C-unwind" fn realm_rs_osdict_dka_avg(_ret: *mut u8, _this: *const u8, _ndx: *mut usize) -> *mut u8 {
    dka_not_implemented(124)
}

/// `CollectionBasePtr clone_collection() const`:
/// `std::make_unique<DictionaryKeyAdapter>(*this)` as a `shared_ptr`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_clone_collection(ret: *mut [usize; 2], this: *const u8) -> *mut [usize; 2] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = operator_new(DKA_SIZE);
        *(obj as *mut *const u8) = (&raw const realm_rs_osdict_vt_dka).add(16);
        sp_copy(obj.add(DKA_DICT).cast(), this.add(DKA_DICT).cast());
        struct Owned(*mut u8);
        impl Drop for Owned {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { realm_rs_osdict_dka_d0(self.0) }
            }
        }
        let owned = Owned(obj);
        let block = operator_new(DKA_DELETER_BLOCK);
        core::mem::forget(owned);
        *(block as *mut *const u8) = (&raw const realm_rs_osdict_vt_sp_dka_deleter).add(16);
        *(block.add(8) as *mut u64) = SP_COUNTS_ONE;
        *(block.add(0x10) as *mut *mut u8) = obj;
        *ret = [obj as usize, block as usize];
        ret
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`; `indices` points to a live `std::vector<size_t>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_sort(this: *const u8, indices: *mut u8, ascending: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_dict(this).sort_keys(&mut *indices.cast(), ascending as u8 != 0)
    }
}
/// `std::optional<bool>` arrives as its two bytes in one register.
///
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`; `indices` points to a live `std::vector<size_t>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_distinct(this: *const u8, indices: *mut u8, _sort_order: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_dict(this).align_indices(&mut *indices.cast())
    }
}
/// `find_any(value)` looks the value up among the keys.
///
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_find_any(this: *const u8, value: Mixed) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_dict(this).find_key(&value).unwrap_or(usize::MAX)
    }
}
/// `get_obj()`: the dictionary's owner object.
///
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_osdict_dka_get_obj(this: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_dict(this).as_ptr().add(DICT_OBJ)
    }
}
/// `get_col_key()`: the dictionary's column key with the key type as its
/// column type.
///
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_get_col_key(this: *const u8) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let d = dka_dict(this);
        let col = d.base().col_key() as u64;
        let key_type = d.key_type() as u32 as u64;
        let index = col & 0xffff;
        let ty = (key_type << 16) & 0x3f_0000;
        let attrs = ((col >> 22) & 0xff) << 22;
        let tag = col & 0x3fff_ffff_c000_0000;
        (index | ty | attrs | tag) as i64
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_has_changed(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::dictionary::base::DictionaryBase::from_ptr(dka_dict(this).as_ptr()).has_changed()
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`; `obj` points to a live `Obj`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_set_owner_obj(this: *mut u8, obj: *const u8, ck: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Dictionary::set_owner(dka_dict(this).as_ptr().cast(), &*obj.cast(), ck)
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`; `parent` points to a `shared_ptr<CollectionParent>`, which is moved from.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_set_owner_parent(this: *mut u8, parent: *mut [*mut u8; 2], index: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        Dictionary::set_owner_parent(dka_dict(this).as_ptr().cast(), SharedPtr::from_raw(core::mem::replace(&mut *parent, [core::ptr::null_mut(); 2])), index)
    }
}

// ---- the adapter's control blocks ----

/// `_M_destroy()` and the deleting destructor of `_Sp_counted_deleter<DictionaryKeyAdapter*>`.
///
/// # Safety
///
/// `this` points to the `_Sp_counted_deleter` block of a `DictionaryKeyAdapter`, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_osdict_sp_dka_deleter_free(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, DKA_DELETER_BLOCK);
    }
}
/// `_M_dispose()`: `delete ptr`.
///
/// # Safety
///
/// `this` points to the `_Sp_counted_deleter` block of a `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_sp_dka_deleter_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = *(this.add(0x10) as *const *mut u8);
        if !obj.is_null() {
            realm_rs_osdict_dka_d0(obj);
        }
    }
}
/// `_M_get_deleter(ti)`: the `default_delete<DictionaryKeyAdapter>` at +0x10
/// for its typeinfo (compared by name).
///
/// # Safety
///
/// `this` points to the `_Sp_counted_deleter` block of a `DictionaryKeyAdapter`; `ti` points to a live `std::type_info`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_osdict_sp_dka_deleter_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let name = *(ti.add(8) as *const *const u8);
        let own = &raw const realm_rs_osdict_ts_default_delete_dka;
        if name == own {
            return this.add(0x10);
        }
        if *name == b'*' {
            return core::ptr::null_mut();
        }
        if strcmp(name, own.add(1)) == 0 {
            this.add(0x10)
        } else {
            core::ptr::null_mut()
        }
    }
}
/// # Safety
///
/// `this` points to the `make_shared` control block of a `DictionaryKeyAdapter`, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_osdict_sp_dka_inplace_free(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, DKA_INPLACE_BLOCK);
    }
}
/// # Safety
///
/// `this` points to the `make_shared` control block of a constructed `DictionaryKeyAdapter`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_sp_dka_inplace_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dka_destroy(this.add(0x10))
    }
}
/// `_Sp_counted_ptr_inplace::_M_get_deleter`: the `make_shared` tag.
///
/// # Safety
///
/// `this` points to a `make_shared` control block; `ti` points to a live `std::type_info`.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_osdict_sp_inplace_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::shared_ptr::InPlaceBlock::<u128>::get_deleter(this.cast(), ti).cast()
    }
}

// ---------------------------------------------------------------------------
// DictionaryChangeSet
// ---------------------------------------------------------------------------

/// `std::string` as its four words.
type StdString = [u64; 4];

/// `DictionaryChangeSet`
#[repr(C)]
pub struct ChangeSet {
    pub(crate) deletions: RawVec<Mixed>,
    pub(crate) insertions: RawVec<Mixed>,
    pub(crate) modifications: RawVec<Mixed>,
    pub(crate) collection_root_was_deleted: bool,
    pub(crate) collection_was_cleared: bool,
    pub(crate) strings: RawVec<StdString>,
}
const _: () = {
    assert!(core::mem::size_of::<ChangeSet>() == 0x68);
    assert!(core::mem::offset_of!(ChangeSet, collection_root_was_deleted) == 0x48);
    assert!(core::mem::offset_of!(ChangeSet, strings) == 0x50);
};

/// `std::string` buffer helpers.
#[inline]
fn str_local(s: *mut StdString) -> *mut u8 {
    (s as *mut u8).wrapping_add(16)
}
/// `std::string()` in place.
///
/// # Safety
///
/// `s` is storage for a `std::string`.
#[inline]
unsafe fn str_init_empty(s: *mut StdString) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*s)[0] = str_local(s) as u64;
        (*s)[1] = 0;
        *str_local(s) = 0;
    }
}
/// `~std::string()`.
///
/// # Safety
///
/// `s` points to a constructed `std::string`, not used again.
#[inline]
unsafe fn str_dispose(s: *mut StdString) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = (*s)[0] as *mut u8;
        if p != str_local(s) {
            operator_delete(p, (*s)[2] as usize + 1);
        }
    }
}
/// The libstdc++ move of a string into raw storage (the source is left
/// empty, local, and disposed, which frees nothing).
///
/// # Safety
///
/// `dst` is storage for a `std::string`; `src` points to a constructed one, which is moved out.
#[inline]
unsafe fn str_relocate(dst: *mut StdString, src: *mut StdString) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let len = (*src)[1] as usize;
        let p = (*src)[0] as *mut u8;
        (*dst)[0] = str_local(dst) as u64;
        if p == str_local(src) {
            core::ptr::copy_nonoverlapping(p, str_local(dst), len + 1);
        } else {
            (*dst)[0] = p as u64;
            (*dst)[2] = (*src)[2];
        }
        (*dst)[1] = len as u64;
        str_init_empty(src);
    }
}

const STRINGS_MAX: usize = isize::MAX as usize / 32;

/// `std::vector<std::string>::reserve(n)`.
///
/// # Safety
///
/// `v` points to a valid `vector<std::string>`.
unsafe fn strings_reserve(v: *mut RawVec<StdString>, n: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if n > STRINGS_MAX {
            throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        let cap = ((*v).c as usize - (*v).b as usize) / 32;
        if cap >= n {
            return;
        }
        let len = (*v).len();
        let nb = operator_new(n * 32) as *mut StdString;
        for i in 0..len {
            str_relocate(nb.add(i), (*v).b.add(i));
        }
        (*v).dealloc();
        (*v).b = nb;
        (*v).e = nb.add(len);
        (*v).c = nb.add(n);
    }
}

/// `std::vector<std::string>::emplace_back()`: an empty string at the end.
///
/// # Safety
///
/// `v` points to a valid `vector<std::string>`.
unsafe fn strings_emplace_empty(v: *mut RawVec<StdString>) -> *mut StdString {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*v).e != (*v).c {
            let s = (*v).e;
            str_init_empty(s);
            (*v).e = s.add(1);
            return s;
        }
        // _M_realloc_insert(end())
        let len = (*v).len();
        if len == STRINGS_MAX {
            throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
        }
        let n = match len.checked_add(len.max(1)) {
            Some(n) if n <= STRINGS_MAX => n,
            _ => STRINGS_MAX,
        };
        let nb = operator_new(n * 32) as *mut StdString;
        str_init_empty(nb.add(len));
        for i in 0..len {
            str_relocate(nb.add(i), (*v).b.add(i));
        }
        (*v).dealloc();
        (*v).b = nb;
        (*v).e = nb.add(len + 1);
        (*v).c = nb.add(n);
        nb.add(len)
    }
}

/// `~vector<std::string>()` / `clear()` of the elements.
///
/// # Safety
///
/// `v` points to a valid `vector<std::string>`.
unsafe fn strings_clear(v: *mut RawVec<StdString>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut s = (*v).b;
        while s != (*v).e {
            str_dispose(s);
            s = s.add(1);
        }
        (*v).e = (*v).b;
    }
}

/// `~DictionaryChangeSet()`: the string store, then the three key vectors
/// (members in reverse order).
///
/// # Safety
///
/// `cs` points to a constructed `DictionaryChangeSet`, not used again.
unsafe fn change_set_destroy(cs: *mut ChangeSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        strings_clear(&raw mut (*cs).strings);
        (*cs).strings.dealloc();
        (*cs).modifications.dealloc();
        (*cs).insertions.dealloc();
        (*cs).deletions.dealloc();
    }
}

/// `DictionaryChangeSet()` with every member empty.
///
/// # Safety
///
/// `cs` is storage for a `DictionaryChangeSet`.
unsafe fn change_set_zero(cs: *mut ChangeSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(cs.cast::<u8>(), 0, core::mem::size_of::<ChangeSet>());
    }
}

/// Destroys a change set on unwind (and on return when armed).
struct ChangeSetGuard(*mut ChangeSet);
impl Drop for ChangeSetGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { change_set_destroy(self.0) }
    }
}

/// `void DictionaryChangeSet::add(std::vector<Mixed>& arr, const Mixed& key)`:
/// a string key gets a copy of its bytes in `m_string_store`.
///
/// # Safety
///
/// `this` points to a constructed `DictionaryChangeSet`; `arr` is one of its key vectors; `key` points to a live `Mixed` whose string bytes stay readable for the call.
#[export_name = "_ZN5realm19DictionaryChangeSet3addERSt6vectorINS_5MixedESaIS2_EERKS2_"]
pub unsafe extern "C-unwind" fn change_set_add(this: *mut ChangeSet, arr: *mut RawVec<Mixed>, key: *const Mixed) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*arr).push(*key);
        if (*key).m_type == MIXED_STRING {
            let s = strings_emplace_empty(&raw mut (*this).strings);
            crate::mixed::use_buffer(&mut *(*arr).e.sub(1), &mut *s.cast());
        }
    }
}

/// Copies every key of `other` into `this` with `add`, then the flags.
///
/// # Safety
///
/// `this` points to a constructed `DictionaryChangeSet`; `other` points to a live one.
unsafe fn change_set_copy_keys(this: *mut ChangeSet, other: *const ChangeSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        for (dst, src) in [
            (&raw mut (*this).deletions, &raw const (*other).deletions),
            (&raw mut (*this).insertions, &raw const (*other).insertions),
            (&raw mut (*this).modifications, &raw const (*other).modifications),
        ] {
            let mut p = (*src).b as *const Mixed;
            while p != (*src).e as *const Mixed {
                let k = *p;
                change_set_add(this, dst, &k);
                p = p.add(1);
            }
        }
        (*this).collection_root_was_deleted = (*other).collection_root_was_deleted;
        (*this).collection_was_cleared = (*other).collection_was_cleared;
    }
}

/// `DictionaryChangeSet(const DictionaryChangeSet&)`
///
/// # Safety
///
/// `this` is storage for a `DictionaryChangeSet`; `other` points to a live one.
#[export_name = "_ZN5realm19DictionaryChangeSetC2ERKS0_"]
pub unsafe extern "C-unwind" fn change_set_c2_copy(this: *mut ChangeSet, other: *const ChangeSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        change_set_zero(this);
        let guard = ChangeSetGuard(this);
        strings_reserve(&raw mut (*this).strings, (*other).strings.len());
        change_set_copy_keys(this, other);
        core::mem::forget(guard);
    }
}
/// # Safety
///
/// `this` is storage for a `DictionaryChangeSet`; `other` points to a live one.
#[export_name = "_ZN5realm19DictionaryChangeSetC1ERKS0_"]
pub unsafe extern "C-unwind" fn change_set_c1_copy(this: *mut ChangeSet, other: *const ChangeSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        change_set_c2_copy(this, other)
    }
}

/// `DictionaryChangeSet& operator=(const DictionaryChangeSet&)`: reserve,
/// clear everything, then copy the keys.
///
/// # Safety
///
/// `this` and `other` point to live `DictionaryChangeSet`s.
#[export_name = "_ZN5realm19DictionaryChangeSetaSERKS0_"]
pub unsafe extern "C-unwind" fn change_set_copy_assign(this: *mut ChangeSet, other: *const ChangeSet) -> *mut ChangeSet {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        strings_reserve(&raw mut (*this).strings, (*other).strings.len());
        strings_clear(&raw mut (*this).strings);
        (*this).deletions.e = (*this).deletions.b;
        (*this).insertions.e = (*this).insertions.b;
        (*this).modifications.e = (*this).modifications.b;
        change_set_copy_keys(this, other);
        this
    }
}

/// `~DictionaryChangeSet()` (inline in the header).
///
/// # Safety
///
/// `this` points to a constructed `DictionaryChangeSet`, not used again.
#[export_name = "_ZN5realm19DictionaryChangeSetD2Ev"]
pub unsafe extern "C-unwind" fn change_set_d2(this: *mut ChangeSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        change_set_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a constructed `DictionaryChangeSet`, not used again.
#[export_name = "_ZN5realm19DictionaryChangeSetD1Ev"]
pub unsafe extern "C-unwind" fn change_set_d1(this: *mut ChangeSet) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        change_set_destroy(this)
    }
}

// ---------------------------------------------------------------------------
// Key-based notifications
// ---------------------------------------------------------------------------

/// `NotificationHandler`: the core dictionary, a duplicate of the read
/// transaction, that transaction's copy of the dictionary, the callback.
#[repr(C)]
struct Handler {
    dict: *mut u8,
    prev_rt: [usize; 2],
    prev_dict: [usize; 2],
    cb: *mut u8,
}
const _: () = assert!(core::mem::size_of::<Handler>() == IMPL_SIZE - 8);

/// `~UniqueFunction()`: the callable's deleting destructor.
///
/// # Safety
///
/// `cb` is null or a heap `UniqueFunction` callable, not used again.
unsafe fn unique_function_destroy(cb: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !cb.is_null() {
            let vt = *(cb as *const *const unsafe extern "C-unwind" fn(*mut u8));
            (*vt.add(UF_D0))(cb);
        }
    }
}

/// `~NotificationHandler()`: the callback, the dictionary copy, the
/// transaction.
///
/// # Safety
///
/// `h` points to a constructed `NotificationHandler`, not used again.
unsafe fn handler_destroy(h: *mut Handler) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unique_function_destroy((*h).cb);
        release((*h).prev_dict[1]);
        release((*h).prev_rt[1]);
    }
}

/// `m_dict.get_table()->get_parent_group()` as the `Transaction`.
///
/// # Safety
///
/// `d` points to a live core `realm::Dictionary`.
unsafe fn dict_transaction(d: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tref = *(d.add(DICT_OBJ) as *const TableRefRepr);
        let t = crate::table_ref::table_ref_arrow(&tref);
        crate::table::columns::get_parent_group(Table::from_ptr(t))
    }
}

/// `void NotificationHandler::operator()(const CollectionChangeSet& c)`
///
/// # Safety
///
/// `h` points to a constructed `NotificationHandler`; `c` points to a live `CollectionChangeSet`.
unsafe fn handler_call(h: *mut Handler, c: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let set = |off: usize| c.add(off) as *const IndexSet;
        let max_keys = super::index_set::index_set_count(set(CCS_DELETIONS), 0, usize::MAX)
            + super::index_set::index_set_count(set(CCS_INSERTIONS), 0, usize::MAX)
            + super::index_set::index_set_count(set(CCS_MODIFICATIONS), 0, usize::MAX);

        // DictionaryChangeSet changes(max_keys);
        let mut changes = core::mem::MaybeUninit::<ChangeSet>::uninit();
        let cs = changes.as_mut_ptr();
        change_set_zero(cs);
        let changes_guard = ChangeSetGuard(cs);
        strings_reserve(&raw mut (*cs).strings, max_keys);

        if max_keys != 0 {
            let mut key = m_null();
            let prev = (*h).prev_dict[0] as *mut u8;
            for_each_index(set(CCS_DELETIONS), |ndx| {
                key = Dictionary::from_ptr(prev).get_key(ndx);
                change_set_add(cs, &raw mut (*cs).deletions, &key);
            });
            for_each_index(set(CCS_INSERTIONS), |ndx| {
                key = Dictionary::from_ptr((*h).dict).get_key(ndx);
                change_set_add(cs, &raw mut (*cs).insertions, &key);
            });
            for_each_index(set(CCS_MODIFICATIONS_NEW), |ndx| {
                key = Dictionary::from_ptr((*h).dict).get_key(ndx);
                change_set_add(cs, &raw mut (*cs).modifications, &key);
            });
        }

        if *c.add(CCS_ROOT_WAS_DELETED) != 0 {
            (*cs).collection_root_was_deleted = true;
            let old = (*h).prev_rt[1];
            (*h).prev_rt = [0, 0];
            release(old);
        } else {
            let current = dict_transaction((*h).dict);
            let v = *(current.add(TRANSACTION_READ_LOCK) as *const [u64; 2]);
            let version = crate::db::VersionId { version: v[0], index: v[1] };
            Transaction::from_ptr((*h).prev_rt[0] as *const u8).advance_read(None, version);
        }
        (*cs).collection_was_cleared = *c.add(CCS_WAS_CLEARED) != 0;

        // m_cb(std::move(changes)): the argument is a moved-to temporary the
        // caller destroys.
        let mut arg = core::mem::MaybeUninit::<ChangeSet>::uninit();
        let a = arg.as_mut_ptr();
        core::ptr::copy_nonoverlapping(cs, a, 1);
        (*cs).deletions = RawVec::null();
        (*cs).insertions = RawVec::null();
        (*cs).modifications = RawVec::null();
        (*cs).strings = RawVec::null();
        let arg_guard = ChangeSetGuard(a);
        let cb = (*h).cb;
        let vt = *(cb as *const *const unsafe extern "C-unwind" fn(*mut u8, *mut ChangeSet));
        (*vt.add(UF_CALL))(cb, a);
        drop(arg_guard);
        drop(changes_guard);
    }
}

/// # Safety
///
/// `this` points to a constructed `CollectionChangeCallback::Impl<NotificationHandler>`; `c` points to a live `CollectionChangeSet`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_impl_after(this: *mut u8, c: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handler_call(this.add(8).cast(), c)
    }
}
/// `~Impl()`
///
/// # Safety
///
/// `this` points to a constructed `Impl<NotificationHandler>`, not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_impl_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = (&raw const realm_rs_osdict_vt_impl).add(16);
        handler_destroy(this.add(8).cast())
    }
}
/// # Safety
///
/// `this` points to a heap `Impl<NotificationHandler>`, not used again.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_impl_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_rs_osdict_impl_d1(this);
        operator_delete(this, IMPL_SIZE);
    }
}
/// # Safety
///
/// `this` points to the `make_shared` control block of an `Impl<NotificationHandler>`, not used again.
#[no_mangle]
pub unsafe extern "C" fn realm_rs_osdict_sp_impl_inplace_free(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, IMPL_BLOCK);
    }
}
/// # Safety
///
/// `this` points to the `make_shared` control block of an `Impl<NotificationHandler>` whose object is constructed.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_sp_impl_inplace_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_rs_osdict_impl_d1(this.add(0x10))
    }
}

/// Destroys the moved-from `std::optional<KeyPathArray>` local.
///
/// # Safety
///
/// `kp` points to a valid `std::optional<KeyPathArray>`.
unsafe fn key_paths_destroy(kp: *mut OptKeyPathsRepr) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let w = kp as *mut [usize; 3];
        if *(kp as *const u8).add(24) == 0 {
            return;
        }
        *(kp as *mut u8).add(24) = 0;
        let [b, e, c] = *w;
        let mut inner = b;
        while inner != e {
            let [ib, _, ic] = *(inner as *const [usize; 3]);
            if ib != 0 {
                operator_delete(ib as *mut u8, ic - ib);
            }
            inner += 24;
        }
        if b != 0 {
            operator_delete(b as *mut u8, c - b);
        }
    }
}

/// `NotificationToken add_key_based_notification_callback(CBFunc cb, std::optional<KeyPathArray>) &`:
/// `add_notification_callback(NotificationHandler(dict(), std::move(cb)), std::move(key_path_array))`.
///
/// # Safety
///
/// `ret` is storage for a `NotificationToken`. `this` points to a live `object_store::Dictionary`. `cb` points to a live `UniqueFunction`, which is moved from. `key_paths` points to a valid `std::optional<KeyPathArray>`.
#[export_name = "_ZNR5realm12object_store10Dictionary35add_key_based_notification_callbackENS_4util14UniqueFunctionIFvNS_19DictionaryChangeSetEEEESt8optionalISt6vectorIS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISC_EESaISE_EEE"]
pub unsafe extern "C-unwind" fn dictionary_add_key_based_notification_callback(
    ret: *mut u8,
    this: *mut u8,
    cb: *mut *mut u8,
    key_paths: *mut OptKeyPathsRepr,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // The key path array, moved into a local destroyed last.
        let mut kp = core::mem::MaybeUninit::<OptKeyPathsRepr>::uninit();
        let kpp = kp.as_mut_ptr();
        *(kpp as *mut u8).add(24) = 0;
        if *(key_paths as *const u8).add(24) != 0 {
            *(kpp as *mut [usize; 3]) = *(key_paths as *const [usize; 3]);
            *(key_paths as *mut [usize; 3]) = [0; 3];
            *(kpp as *mut u8).add(24) = 1;
        }
        struct KeyPaths(*mut OptKeyPathsRepr);
        impl Drop for KeyPaths {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { key_paths_destroy(self.0) }
            }
        }
        let _kp_guard = KeyPaths(kpp);

        // NotificationHandler(dict(), std::move(cb))
        let mut h = Handler { dict: dict(this).as_ptr(), prev_rt: [0, 0], prev_dict: [0, 0], cb: *cb };
        *cb = core::ptr::null_mut();
        struct HandlerGuard(*mut Handler);
        impl Drop for HandlerGuard {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { handler_destroy(self.0) }
            }
        }
        let hg = HandlerGuard(&mut h);
        let tr = dict_transaction(h.dict);
        transaction_duplicate((&raw mut h.prev_rt).cast(), Transaction::from_ptr(tr));
        let mut copy = [0usize; 2];
        transaction_import_copy_of((&raw mut copy).cast(), h.prev_rt[0] as *mut u8, h.dict);
        let cast = if copy[0] != 0 {
            __dynamic_cast(copy[0] as *const u8, &raw const TI_COLLECTION_BASE, &raw const TI_DICTIONARY, 0)
        } else {
            core::ptr::null_mut()
        };
        if cast.is_null() {
            release(copy[1]);
        } else {
            h.prev_dict = [cast as usize, copy[1]];
        }

        // CollectionChangeCallback(std::move(handler)): make_shared<Impl<NotificationHandler>>.
        let block = operator_new(IMPL_BLOCK);
        core::mem::forget(hg);
        *(block as *mut *const u8) = (&raw const realm_rs_osdict_vt_sp_impl_inplace).add(16);
        *(block.add(8) as *mut u64) = SP_COUNTS_ONE;
        let imp = block.add(0x10);
        *(imp as *mut *const u8) = (&raw const realm_rs_osdict_vt_impl).add(16);
        (imp.add(8) as *mut Handler).write(h);
        let mut callback = SpTemp([imp as usize, block as usize]);

        super::collection::collection_add_notification_callback(ret, this, &mut callback.0, kpp);
        drop(callback);
        ret
    }
}
