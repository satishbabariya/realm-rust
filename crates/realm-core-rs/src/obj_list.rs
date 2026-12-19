//! Port of `realm/obj_list.cpp`: the out-of-line `ObjList::~ObjList()`, which
//! is the key function of `ObjList`. That makes obj_list.o the only object to
//! emit the `ObjList` vtable and RTTI, so they are defined here too.
//!
//! `ObjList` is the abstract base of `TableView`, `LnkLst`, `LnkSet` and the
//! other object lists. It has no data members, only a vptr, so its size is 8.
//! The three inline virtuals in its vtable (`matches`, `get_owning_obj`,
//! `get_owning_col_key`) are COMDAT in obj_list.o and table_view.o. obj_list.o
//! comes first in the archive, so a Rust reference to them would extract it:
//! they are defined here as well.

use crate::abi::layout as L;

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "__cxa_pure_virtual"]
    fn cxa_pure_virtual();
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
}

/// `ObjList::~ObjList()` D1/D2: nothing to destroy.
#[export_name = "_ZN5realm7ObjListD1Ev"]
pub extern "C" fn obj_list_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm7ObjListD2Ev"]
pub extern "C" fn obj_list_d2(_this: *mut u8) {}
/// `ObjList::~ObjList()` D0: `operator delete(this, sizeof(ObjList))`.
#[export_name = "_ZN5realm7ObjListD0Ev"]
pub unsafe extern "C" fn obj_list_d0(this: *mut u8) {
    operator_delete(this, 8);
}

/// `virtual bool ObjList::matches(const ObjList&) const { return true; }`
#[export_name = "_ZNK5realm7ObjList7matchesERKS0_"]
pub extern "C" fn obj_list_matches(_this: *const u8, _other: *const u8) -> bool {
    true
}

/// `virtual Obj ObjList::get_owning_obj() const { return {}; }`: a
/// default-constructed `Obj` (64 bytes, returned through sret). The bytes are
/// copied from the oracle's code: all zero, except the null `ObjKey` (-1) at
/// offset 16 and 16 bytes of all ones at offset 40.
#[export_name = "_ZNK5realm7ObjList14get_owning_objEv"]
pub unsafe extern "C" fn obj_list_get_owning_obj(ret: *mut u8, _this: *const u8) -> *mut u8 {
    core::ptr::write_bytes(ret, 0, L::Obj_SIZE);
    *(ret.add(16) as *mut i64) = -1;
    core::ptr::write_bytes(ret.add(40), 0xff, 16);
    ret
}

/// `virtual ColKey ObjList::get_owning_col_key() const { return {}; }`: the
/// null ColKey.
#[export_name = "_ZNK5realm7ObjList18get_owning_col_keyEv"]
pub extern "C" fn obj_list_get_owning_col_key(_this: *const u8) -> i64 {
    0x7fff_ffff_ffff_ffff
}

#[export_name = "_ZTSN5realm7ObjListE"]
pub static TS_OBJ_LIST: [u8; 17] = *b"N5realm7ObjListE\0";

#[export_name = "_ZTIN5realm7ObjListE"]
pub static TI_OBJ_LIST: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_OBJ_LIST.as_ptr()),
];

const PURE: Slot = Slot(cxa_pure_virtual as *const u8);

/// Layout copied from obj_list.o: offset-to-top, typeinfo, D1, D0, eight pure
/// virtuals (size, get_target_table, get_key, get_object, sync_if_needed,
/// get_dependencies, is_in_sync, clone_obj_list), then the three inline ones.
#[export_name = "_ZTVN5realm7ObjListE"]
pub static OBJ_LIST_VTABLE: [Slot; 15] = [
    Slot(core::ptr::null()),
    Slot(TI_OBJ_LIST.as_ptr().cast()),
    Slot(obj_list_d1 as *const u8),
    Slot(obj_list_d0 as *const u8),
    PURE,
    PURE,
    PURE,
    PURE,
    PURE,
    PURE,
    PURE,
    PURE,
    Slot(obj_list_matches as *const u8),
    Slot(obj_list_get_owning_obj as *const u8),
    Slot(obj_list_get_owning_col_key as *const u8),
];
