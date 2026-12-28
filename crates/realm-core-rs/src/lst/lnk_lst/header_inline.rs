//! The inline virtuals of `LnkLst` (list.hpp) and of its base `ObjCollectionBase<LstBase>`
//! (collection.hpp). thread_safe_reference.cpp.o was the last C++ object to define them.
//!
//! Each one follows the header: `update_if_needed()` of the `LnkLst` first, then the call on the
//! inner `Lst<ObjKey>` at the real index. The thunks get the `ObjList` base, at [`OBJ_LIST`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use super::{LnkLst, OBJ_LIST};
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::collection_parent::set_t::OptBoolArg;
use crate::collection_parent::{OptM, Owner, SpDeleter, M};
use crate::cxx::operator_delete;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::obj::Obj;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::terminate::terminate as util_terminate;
use crate::types::{data_type, Mixed, ObjLink, TableRef};

extern "C" {
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm6LnkLstESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTSSt14default_deleteIN5realm6LnkLstEE"]
    static DEFAULT_DELETE_NAME: [u8; 0];
}

/// `REALM_TERMINATE("Not implemented yet")` at `line` of list.hpp.
#[cold]
fn not_implemented(line: i64) -> ! {
    // `__FILE__` as the oracle was compiled.
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/list.hpp\0");
    // SAFETY: the message and `FILE` end with a NUL, and the list of values is empty.
    unsafe { util_terminate(c"Not implemented yet".as_ptr().cast(), FILE.as_ptr(), line, &mut [0, 0]) }
}

impl LnkLst {
    fn inner_base(&self) -> &CollectionBaseImpl {
        self.list.base()
    }

    /// `clone_linklist()`: a copy that the caller owns, after an update.
    fn clone_linklist(&self) -> *mut Self {
        self.update_if_needed(); // Throws
        self.clone_unique() // Throws
    }

    /// `is_attached()`
    fn attached(&self) -> bool {
        self.inner_base().is_attached(CollectionType::List)
    }

    /// `get_any(ndx)`: a typed link to the target table.
    fn get_any(&self, ndx: usize) -> M {
        self.update_if_needed(); // Throws
        let key = self.list.get(self.unresolved.to_real(ndx)); // Throws
        let table = self.inner_base().target_table(); // Throws
        // SAFETY: the target table is alive as long as the list is used.
        let table_key = unsafe { Table::from_ref(&table) }.key();
        Mixed::from_link(ObjLink::new(key, table_key))
    }

    /// `find_any(value)`
    fn find_any(&self, value: &M) -> usize {
        if value.is_null() {
            return self.find_first(-1); // Throws
        }
        if value.is_type(data_type::LINK) {
            return self.find_first(value.int_val()); // Throws
        }
        if value.is_type(data_type::TYPED_LINK) {
            let link = value.link();
            let table = self.inner_base().target_table(); // Throws
            // SAFETY: the target table is alive as long as the list is used.
            if link.table == unsafe { Table::from_ref(&table) }.key() {
                return self.find_first(link.key); // Throws
            }
        }
        usize::MAX
    }

    /// `ObjCollectionBase::get_dependencies(versions)`
    fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>) {
        if self.attached() {
            let table: TableRef = self.inner_base().obj_table();
            // SAFETY: an attached list has an owner with a table that is alive.
            let table = unsafe { Table::from_ref(&table) };
            versions.push([table.key().into(), table.content_version()]); // Throws
        }
    }

    /// `ObjCollectionBase::get_owning_obj()`
    fn owning_obj(&self) -> Obj {
        // SAFETY: the object is a plain value, and nothing changes it now.
        unsafe { (*self.obj()).clone() }
    }
}

/// `delete this`, for a list from `operator new` that is not used again. Use in an `unsafe` block.
macro_rules! delete_list {
    ($this:expr) => {{
        let this: *mut LnkLst = $this;
        LnkLst::destroy(this);
        operator_delete(this.cast(), L::LnkLst_SIZE);
    }};
}

/// The list whose `ObjList` base is at `$this`. Use in an `unsafe` block, for a pointer from C++.
macro_rules! from_obj_list {
    ($this:expr) => {
        LnkLst::from_ptr($this.sub(OBJ_LIST))
    };
}

// --- LnkLst --------------------------------------------------------------------------------------

export!("_ZN5realm6LnkLstD1Ev", unsafe fn(this: *mut LnkLst) {
    // SAFETY: C++ destroys the list once.
    unsafe { LnkLst::destroy(this) }
});
export!("_ZN5realm6LnkLstD0Ev", unsafe fn(this: *mut LnkLst) {
    // SAFETY: C++ deletes the list once, and allocated it.
    unsafe { delete_list!(this) }
});
export!("_ZThn8_N5realm6LnkLstD1Ev", unsafe fn(this: *mut u8) {
    // SAFETY: C++ destroys the list of this `ObjList` once.
    unsafe { LnkLst::destroy(this.sub(OBJ_LIST).cast()) }
});
export!("_ZThn8_N5realm6LnkLstD0Ev", unsafe fn(this: *mut u8) {
    // SAFETY: C++ deletes the list of this `ObjList` once, and allocated it.
    unsafe { delete_list!(this.sub(OBJ_LIST).cast()) }
});
export!("_ZNK5realm6LnkLst4sizeEv", fn(this: &LnkLst) -> usize { this.len() });
export!("_ZThn8_NK5realm6LnkLst4sizeEv", unsafe fn(this: *const u8) -> usize {
    // SAFETY: C++ passes the `ObjList` of a list.
    unsafe { from_obj_list!(this) }.len() // Throws
});
export!("_ZNK5realm6LnkLst7get_keyEm", fn(this: &LnkLst, ndx: usize) -> i64 { this.get(ndx) });
export!("_ZThn8_NK5realm6LnkLst7get_keyEm", unsafe fn(this: *const u8, ndx: usize) -> i64 {
    // SAFETY: C++ passes the `ObjList` of a list.
    unsafe { from_obj_list!(this) }.get(ndx) // Throws
});
export!("_ZNK5realm6LnkLst10get_objectEm", fn(this: &LnkLst, ndx: usize) -> Obj { this.object(ndx) });
export!("_ZThn8_NK5realm6LnkLst10get_objectEm", unsafe fn(this: *const u8, ndx: usize) -> Obj {
    // SAFETY: C++ passes the `ObjList` of a list.
    unsafe { from_obj_list!(this) }.object(ndx) // Throws
});
export!("_ZNK5realm6LnkLst7is_nullEm", fn(this: &LnkLst, ndx: usize) -> bool {
    this.update_if_needed(); // Throws
    this.list.is_null(this.unresolved.to_real(ndx)) // Throws
});
export!("_ZNK5realm6LnkLst7get_anyEm", fn(this: &LnkLst, ndx: usize) -> M { this.get_any(ndx) });
export!("_ZN5realm6LnkLst5clearEv", fn(this: &LnkLst) {
    this.list.clear(); // Throws
    this.unresolved.clear();
});
export!("_ZNK5realm6LnkLst3minEPm", noexcept fn(_this: &LnkLst, _ndx: *mut usize) -> OptM { not_implemented(1214) });
export!("_ZNK5realm6LnkLst3maxEPm", noexcept fn(_this: &LnkLst, _ndx: *mut usize) -> OptM { not_implemented(1220) });
export!("_ZNK5realm6LnkLst3sumEPm", noexcept fn(_this: &LnkLst, _cnt: *mut usize) -> OptM { not_implemented(1226) });
export!("_ZNK5realm6LnkLst3avgEPm", noexcept fn(_this: &LnkLst, _cnt: *mut usize) -> OptM { not_implemented(1232) });
export!("_ZNK5realm6LnkLst4sortERSt6vectorImSaImEEb",
    noexcept fn(_this: &LnkLst, _indices: &mut StdVec<usize>, _ascending: u32) { not_implemented(1244) }
);
export!("_ZNK5realm6LnkLst8distinctERSt6vectorImSaImEESt8optionalIbE",
    noexcept fn(_this: &LnkLst, _indices: &mut StdVec<usize>, _order: OptBoolArg) { not_implemented(1251) }
);
// The results are `unique_ptr` and `shared_ptr`, which are returned in memory.
export!("_ZNK5realm6LnkLst16clone_collectionEv",
    fn(result: &mut MaybeUninit<[*mut u8; 2]>, this: &LnkLst) -> *mut u8 {
        let copy = Owner { collection: this.clone_linklist().cast(), delete: |list| {
            // SAFETY: the owner has the only pointer to the list.
            unsafe { delete_list!(list.cast()) }
        } }; // Throws
        core::ptr::from_mut(result.write(copy.into_shared(&raw const SP_DELETER_VTABLE))).cast() // Throws
    }
);
export!("_ZNK5realm6LnkLst5cloneEv", fn(result: &mut MaybeUninit<*mut LnkLst>, this: &LnkLst) -> *mut u8 {
    core::ptr::from_mut(result.write(this.clone_linklist())).cast() // Throws
});
export!("_ZNK5realm6LnkLst14clone_obj_listEv", fn(result: &mut MaybeUninit<*mut u8>, this: &LnkLst) -> *mut u8 {
    let copy = this.clone_linklist(); // Throws
    core::ptr::from_mut(result.write(copy.cast::<u8>().wrapping_add(OBJ_LIST))).cast()
});
export!("_ZThn8_NK5realm6LnkLst14clone_obj_listEv",
    unsafe fn(result: &mut MaybeUninit<*mut u8>, this: *const u8) -> *mut u8 {
        // SAFETY: C++ passes the `ObjList` of a list.
        let copy = unsafe { from_obj_list!(this) }.clone_linklist(); // Throws
        core::ptr::from_mut(result.write(copy.cast::<u8>().wrapping_add(OBJ_LIST))).cast()
    }
);
export!("_ZNK5realm6LnkLst7get_objEv", noexcept fn(this: &LnkLst) -> *const Obj { this.obj() });
export!("_ZNK5realm6LnkLst11is_attachedEv", noexcept fn(this: &LnkLst) -> bool { this.attached() });
export!("_ZNK5realm6LnkLst11has_changedEv", noexcept fn(this: &LnkLst) -> bool {
    this.list.as_list().has_changed()
});
export!("_ZNK5realm6LnkLst11get_col_keyEv", noexcept fn(this: &LnkLst) -> i64 { this.col_key() });
export!("_ZNK5realm6LnkLst19get_collection_typeEv", noexcept fn(_this: &LnkLst) -> CollectionType {
    CollectionType::List
});
export!("_ZNK5realm6LnkLst8get_pathEv", noexcept fn(this: &LnkLst) -> FullPath { this.inner_base().path() });
export!("_ZNK5realm6LnkLst14get_short_pathEv", noexcept fn(this: &LnkLst) -> Path {
    this.inner_base().short_path()
});
export!("_ZNK5realm6LnkLst15get_stable_pathEv", noexcept fn(this: &LnkLst) -> LocalVec<u64> {
    this.inner_base().stable_path()
});
export!("_ZN5realm6LnkLst9set_ownerERKNS_3ObjENS_6ColKeyE", unsafe fn(this: *mut LnkLst, owner: &Obj, col: i64) {
    // SAFETY: C++ passes a list.
    unsafe { CollectionBaseImpl::set_owner(&raw mut (*this).list.list.base, owner, col) } // Throws
});
export!("_ZN5realm6LnkLst9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE",
    unsafe fn(this: *mut LnkLst, parent: &mut SharedPtr, index: u64) {
        // SAFETY: C++ passes a list, and a parent that is not null.
        unsafe {
            let parent = core::mem::replace(parent, SharedPtr::null());
            CollectionBaseImpl::set_owner_parent(&raw mut (*this).list.list.base, parent, index) // Throws
        }
    }
);
export!("_ZNK5realm6LnkLst13get_data_typeEv", noexcept fn(_this: &LnkLst) -> i32 { data_type::LINK });
export!("_ZN5realm6LnkLst8set_nullEm", fn(this: &LnkLst, ndx: usize) {
    this.update_if_needed(); // Throws
    this.list.set_null(this.unresolved.to_real(ndx)) // Throws
});
export!("_ZN5realm6LnkLst7set_anyEmNS_5MixedE", unsafe fn(this: &LnkLst, ndx: usize, value: M) {
    this.update_if_needed(); // Throws
    let ndx = this.unresolved.to_real(ndx);
    // SAFETY: C++ passes a valid value.
    unsafe { this.list.set(ndx, this.list.value_of(&value)) }; // Throws
});
export!("_ZN5realm6LnkLst11insert_nullEm", fn(this: &LnkLst, ndx: usize) {
    this.update_if_needed(); // Throws
    this.list.insert_null(this.unresolved.to_real(ndx)) // Throws
});
export!("_ZN5realm6LnkLst10insert_anyEmNS_5MixedE", unsafe fn(this: &LnkLst, ndx: usize, value: M) {
    this.update_if_needed(); // Throws
    let ndx = this.unresolved.to_real(ndx);
    // SAFETY: C++ passes a valid value.
    unsafe { this.list.insert(ndx, this.list.value_of(&value)) } // Throws
});
export!("_ZNK5realm6LnkLst8find_anyENS_5MixedE", fn(this: &LnkLst, value: M) -> usize { this.find_any(&value) });
export!("_ZN5realm6LnkLst6resizeEm", fn(this: &LnkLst, new_len: usize) {
    this.update_if_needed(); // Throws
    this.list.resize(new_len + this.unresolved.len()) // Throws
});
export!("_ZN5realm6LnkLst6removeEmm", fn(this: &LnkLst, from: usize, to: usize) {
    this.update_if_needed(); // Throws
    this.list.remove_range(this.unresolved.to_real(from), this.unresolved.to_real(to)); // Throws
    this.update_unresolved(); // Throws
});
export!("_ZN5realm6LnkLst4moveEmm", fn(this: &LnkLst, from: usize, to: usize) {
    this.update_if_needed(); // Throws
    this.list.move_element(this.unresolved.to_real(from), this.unresolved.to_real(to)) // Throws
});
export!("_ZN5realm6LnkLst4swapEmm", fn(this: &LnkLst, ndx1: usize, ndx2: usize) {
    this.update_if_needed(); // Throws
    this.list.swap(this.unresolved.to_real(ndx1), this.unresolved.to_real(ndx2)) // Throws
});
export!("_ZNK5realm6LnkLst19do_update_if_neededEv", fn(this: &LnkLst) -> UpdateStatus {
    this.list.update_if_needed() // Throws
});
export!("_ZNK5realm6LnkLst16get_mutable_treeEv", noexcept fn(this: &LnkLst) -> *mut u8 { this.list.tree_ptr() });

// --- ObjCollectionBase<LstBase> ------------------------------------------------------------------


/// `matches(other)`: whether the owner and the column are the same. `$other` is an `ObjList` from
/// C++. Use in an `unsafe` block.
macro_rules! matches {
    ($this:expr, $other:expr) => {{
        type OwningObj = unsafe extern "C-unwind" fn(*const u8) -> Obj;
        type OwningColKey = unsafe extern "C-unwind" fn(*const u8) -> i64;
        let (this, other): (&LnkLst, *const u8) = ($this, $other);
        let key = this.owning_obj().key;
        let object = vtable_fn::<OwningObj>(other, L::ObjList_get_owning_obj_VSLOT)(other); // Throws
        key == object.key && {
            let col = vtable_fn::<OwningColKey>(other, L::ObjList_get_owning_col_key_VSLOT)(other); // Throws
            this.col_key() == col
        }
    }};
}

export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE16get_dependenciesERNS_13TableVersionsE",
    fn(this: &LnkLst, versions: &mut StdVec<[u64; 2]>) { this.add_dependencies(versions) }
);
export!("_ZThn8_NK5realm17ObjCollectionBaseINS_7LstBaseEE16get_dependenciesERNS_13TableVersionsE",
    unsafe fn(this: *const u8, versions: &mut StdVec<[u64; 2]>) {
        // SAFETY: C++ passes the `ObjList` of a list.
        unsafe { from_obj_list!(this) }.add_dependencies(versions) // Throws
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE14sync_if_neededEv", fn(this: &LnkLst) {
    this.update_if_needed(); // Throws
});
export!("_ZThn8_NK5realm17ObjCollectionBaseINS_7LstBaseEE14sync_if_neededEv", unsafe fn(this: *const u8) {
    // SAFETY: C++ passes the `ObjList` of a list.
    unsafe { from_obj_list!(this) }.update_if_needed(); // Throws
});
export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE10is_in_syncEv", noexcept fn(_this: *const u8) -> bool { true });
export!("_ZThn8_NK5realm17ObjCollectionBaseINS_7LstBaseEE10is_in_syncEv",
    noexcept fn(_this: *const u8) -> bool { true }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE16get_target_tableEv", fn(this: &LnkLst) -> TableRef {
    this.inner_base().target_table() // Throws
});
export!("_ZThn8_NK5realm17ObjCollectionBaseINS_7LstBaseEE16get_target_tableEv",
    unsafe fn(this: *const u8) -> TableRef {
        // SAFETY: C++ passes the `ObjList` of a list.
        unsafe { from_obj_list!(this) }.inner_base().target_table() // Throws
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE17clone_as_obj_listEv",
    fn(result: &mut MaybeUninit<*mut u8>, this: &LnkLst) -> *mut u8 {
        let copy = this.clone_linklist(); // Throws
        core::ptr::from_mut(result.write(copy.cast::<u8>().wrapping_add(OBJ_LIST))).cast()
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE14get_owning_objEv", fn(this: &LnkLst) -> Obj {
    this.owning_obj()
});
export!("_ZThn8_NK5realm17ObjCollectionBaseINS_7LstBaseEE14get_owning_objEv", unsafe fn(this: *const u8) -> Obj {
    // SAFETY: C++ passes the `ObjList` of a list.
    unsafe { from_obj_list!(this) }.owning_obj()
});
export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE18get_owning_col_keyEv", fn(this: &LnkLst) -> i64 {
    this.col_key()
});
export!("_ZThn8_NK5realm17ObjCollectionBaseINS_7LstBaseEE18get_owning_col_keyEv",
    unsafe fn(this: *const u8) -> i64 {
        // SAFETY: C++ passes the `ObjList` of a list.
        unsafe { from_obj_list!(this) }.col_key()
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7LstBaseEE7matchesERKNS_7ObjListE",
    unsafe fn(this: &LnkLst, other: *const u8) -> bool {
        // SAFETY: C++ passes an `ObjList`. The slots have these signatures.
        unsafe { matches!(this, other) }
    }
);
export!("_ZThn8_NK5realm17ObjCollectionBaseINS_7LstBaseEE7matchesERKNS_7ObjListE",
    unsafe fn(this: *const u8, other: *const u8) -> bool {
        // SAFETY: C++ passes the `ObjList` of a list, and another `ObjList`. The slots have these
        // signatures.
        unsafe { matches!(from_obj_list!(this), other) }
    }
);

// --- _Sp_counted_deleter<LnkLst*, default_delete<LnkLst>>, of `clone_collection()` ----------------

export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkLstESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv", unsafe fn(this: &SpDeleter) {
    // SAFETY: the block owns the list, and C++ calls this once.
    unsafe {
        if !this.object.is_null() {
            delete_list!(this.object.cast())
        }
    }
});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkLstESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev", noexcept fn(_this: *mut u8) {});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkLstESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev", noexcept fn(_this: *mut u8) {});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkLstESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev", unsafe noexcept fn(this: *mut SpDeleter) {
    // SAFETY: C++ frees the block once.
    unsafe { SpDeleter::free(this) }
});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkLstESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv", unsafe noexcept fn(this: *mut SpDeleter) {
    // SAFETY: C++ frees the block once.
    unsafe { SpDeleter::free(this) }
});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkLstESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info", unsafe noexcept fn(this: &SpDeleter, type_info: *const u8) -> *mut u8 {
    // SAFETY: C++ passes a `std::type_info`. The other name is a string.
    unsafe { this.get_deleter(type_info, (&raw const DEFAULT_DELETE_NAME).cast()) }
});
