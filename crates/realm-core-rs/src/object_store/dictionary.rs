//! Port of `object-store/dictionary.cpp`: `object_store::Dictionary`, the
//! object-store accessor for a dictionary property, and
//! `DictionaryChangeSet`, the key-based change set its key-based
//! notification callbacks receive.
//!
//! [`Dictionary`] is an ordinary Rust type, see `collection.rs`. Its methods forward to the core
//! dictionary, which is ported in `crate::dictionary`.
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
//! hand-written below (`realm_rs_osdict_*`) slot for slot.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
pub(crate) use super::collection::Dictionary;
use super::index_set::{for_each_index, RawVec, Set as IndexSet};
use super::object::{sp_copy, OptKeyPathsRepr};
use super::results::core_impl::construct_from_collection;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use core::mem::{offset_of, size_of};

use crate::cxx::{operator_delete, operator_new};
use crate::db::sp_release;
use crate::dictionary::Dictionary as CoreDictionary;
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::types::data_type;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::table_ref::TableRefRepr;
use crate::transaction::duplicate as transaction_duplicate;
use crate::transaction::Transaction;
use crate::transaction::import::import_copy_of_collection as transaction_import_copy_of;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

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

/// Releases a control block, if there is one.
///
/// # Safety
/// `ctrl` must be 0 or a control block, and the caller gives up a reference to it.
unsafe fn release(ctrl: usize) {
    if ctrl != 0 {
        // SAFETY: same contract.
        unsafe { sp_release(ctrl as *mut u8) }
    }
}

/// `DictionaryKeyAdapter`: the keys of a dictionary as a collection.
#[repr(C)]
struct KeyAdapter {
    vptr: *const u8,
    /// The [`CoreDictionary`].
    dictionary: SharedPtr,
}
const _: () = {
    assert!(size_of::<KeyAdapter>() == DKA_SIZE && offset_of!(KeyAdapter, dictionary) == DKA_DICT);
    assert!(size_of::<InPlaceBlock<KeyAdapter>>() == DKA_INPLACE_BLOCK);
};

// ---------------------------------------------------------------------------
// The accessor
// ---------------------------------------------------------------------------

impl Dictionary {
    fn elements(&self) -> &CoreDictionary {
        // SAFETY: all dictionaries are of this class.
        unsafe { self.core_as() } // Throws
    }

    /// `find_any(value)`: the index, or `usize::MAX`.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_any(&self, value: Mixed) -> usize {
        // SAFETY: same contract.
        unsafe { self.elements().find_first(value) }.unwrap_or(usize::MAX) // Throws
    }

    /// `insert_embedded(key)`: a new object with this key.
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn insert_embedded(&self, key: StringData) -> Obj {
        // SAFETY: same contract.
        unsafe { self.elements().create_and_insert(key.into()) } // Throws
    }

    /// `insert_any(key, value)`: the index, and whether the key is new.
    ///
    /// # Safety
    /// The key and the data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn insert_any(&self, key: StringData, value: Mixed) -> (usize, bool) {
        // SAFETY: same contract.
        unsafe { self.elements().insert(key.into(), value) } // Throws
    }

    /// `try_erase(key)`: whether it was there.
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn try_erase(&self, key: StringData) -> bool {
        self.verify_in_transaction();
        // SAFETY: same contract.
        unsafe { self.elements().try_erase(key.into()) } // Throws
    }

    pub(crate) fn remove_all(&self) {
        self.verify_in_transaction();
        self.elements().clear() // Throws
    }

    /// `get_object(key)`: the linked object.
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn object(&self, key: StringData) -> Obj {
        // SAFETY: same contract.
        let obj = unsafe { self.elements().get_object(&key.into()) }; // Throws
        self.record_audit_read(&obj); // Throws
        obj
    }

    /// `try_get_any(key)`
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn try_get_any(&self, key: StringData) -> Option<Mixed> {
        // SAFETY: same contract.
        let value = unsafe { self.elements().try_get(&key.into()) }; // Throws
        if let Some(value) = &value {
            self.record_audit_read_of(value); // Throws
        }
        value
    }

    /// `get_pair(ndx)`: the key and the value.
    pub(crate) fn pair(&self, ndx: usize) -> (StringData, Mixed) {
        self.verify_attached();
        let (key, value) = self.elements().get_pair(ndx); // Throws
        self.record_audit_read_of(&value); // Throws
        (key.get_string(), value)
    }

    /// `contains(key)`
    ///
    /// # Safety
    /// The key must be readable.
    pub(crate) unsafe fn contains(&self, key: StringData) -> bool {
        // SAFETY: same contract.
        unsafe { self.elements().find_key(&key.into()) }.is_some() // Throws
    }

    /// `get_keys()`: the keys as `Results`.
    ///
    /// # Safety
    /// `results` must be memory for a `Results`.
    pub(crate) unsafe fn keys(&self, results: *mut u8) {
        self.verify_attached();
        self.elements();
        // SAFETY: same contract. The vtables are those of the adapter and its control block, whose
        // other fields are written here.
        unsafe {
            let keys = InPlaceBlock::<KeyAdapter>::make_shared(&raw const realm_rs_osdict_vt_sp_dka_inplace, |this| {
                this.write(KeyAdapter {
                    vptr: (&raw const realm_rs_osdict_vt_dka).add(16),
                    dictionary: self.core_ptr().clone(),
                })
            }); // Throws
            construct_from_collection(results, self.realm().clone(), keys) // Throws
        }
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
unsafe fn dka_dict<'a>(this: *const u8) -> &'a CoreDictionary {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        CoreDictionary::from_ptr(*(this.add(DKA_DICT) as *const *mut u8))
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
        CoreDictionary::set_owner(dka_dict(this).as_ptr().cast(), &*obj.cast(), ck)
    }
}
/// # Safety
///
/// `this` points to a live `DictionaryKeyAdapter`; `parent` points to a `shared_ptr<CollectionParent>`, which is moved from.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_rs_osdict_dka_set_owner_parent(this: *mut u8, parent: *mut [*mut u8; 2], index: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        CoreDictionary::set_owner_parent(dka_dict(this).as_ptr().cast(), SharedPtr::from_raw(core::mem::replace(&mut *parent, [core::ptr::null_mut(); 2])), index)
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
        if (*key).is_type(data_type::STRING) {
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
            let mut key = Mixed::NULL;
            let prev = (*h).prev_dict[0] as *mut u8;
            for_each_index(set(CCS_DELETIONS), |ndx| {
                key = CoreDictionary::from_ptr(prev).get_key(ndx);
                change_set_add(cs, &raw mut (*cs).deletions, &key);
            });
            for_each_index(set(CCS_INSERTIONS), |ndx| {
                key = CoreDictionary::from_ptr((*h).dict).get_key(ndx);
                change_set_add(cs, &raw mut (*cs).insertions, &key);
            });
            for_each_index(set(CCS_MODIFICATIONS_NEW), |ndx| {
                key = CoreDictionary::from_ptr((*h).dict).get_key(ndx);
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
/// `ret` is storage for a `NotificationToken`. `cb` points to a live `UniqueFunction`, which is moved from. `key_paths` points to a valid `std::optional<KeyPathArray>`.
pub(crate) unsafe fn add_key_based_notification_callback(
    ret: *mut u8,
    this: &mut Dictionary,
    cb: *mut *mut u8,
    key_paths: *mut OptKeyPathsRepr,
) {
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
        let mut h = Handler { dict: this.elements().as_ptr(), prev_rt: [0, 0], prev_dict: [0, 0], cb: *cb };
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
        let mut callback = SharedPtr::from_raw([imp, block]);

        this.add_notification_callback(ret, &mut callback, kpp);
    }
}
