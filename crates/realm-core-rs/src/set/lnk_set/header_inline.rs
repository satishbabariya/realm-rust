//! The inline virtuals of `LnkSet` (set.hpp) and of its base `ObjCollectionBase<SetBase>`
//! (collection.hpp). thread_safe_reference.cpp.o was the last C++ object to define them.
//!
//! Each one follows the header: `update_if_needed()` of the `LnkSet` first, then the call on the
//! inner `Set<ObjKey>` at the real index. The thunks get the `ObjList` base, at [`OBJ_LIST`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;

use super::{LinkSetBase, LnkSet, OBJ_LIST};
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::collection::unresolved::Unresolved;
use crate::collection_parent::set_t::{OptBoolArg, Pair, Set};
use crate::collection_parent::{OptM, Owner, SpDeleter, M};
use crate::cxx::operator_delete;
use crate::libstdcxx::{CxxBox, LocalVec, StdVec};
use crate::obj::Obj;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::terminate::terminate as util_terminate;
use crate::types::{data_type, Mixed, ObjLink, TableRef};

extern "C" {
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm6LnkSetESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_VTABLE: [*const u8; 0];
    #[link_name = "_ZTSSt14default_deleteIN5realm6LnkSetEE"]
    static DEFAULT_DELETE_NAME: [u8; 0];
}

/// `REALM_TERMINATE("Not implemented")` at `line` of set.hpp.
#[cold]
fn not_implemented(line: i64) -> ! {
    // `__FILE__` as the oracle was compiled.
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/set.hpp\0");
    // SAFETY: the message and `FILE` end with a NUL, and the list of values is empty.
    unsafe { util_terminate(c"Not implemented".as_ptr().cast(), FILE.as_ptr(), line, &mut [0, 0]) }
}

impl Unresolved {
    /// `real_is_unresolved(ndx)`: the first real index of a virtual one is never unresolved.
    fn has_real(&self, ndx: usize) -> bool {
        self.to_real(self.to_virtual(ndx)) != ndx
    }
}

impl LnkSet {
    fn inner_base(&self) -> &CollectionBaseImpl {
        &self.set.base
    }

    /// `clone_linkset()`: a copy that the caller owns, after an update.
    fn clone_linkset(&self) -> *mut Self {
        self.update_if_needed(); // Throws
        // SAFETY: this constructs a set: the base, its links, then the inner set.
        unsafe {
            CxxBox::construct(|this: *mut Self| {
                addr_of_mut!((*this).base).write(LinkSetBase::new());
                (*this).base.unresolved.copy_from(&self.base.unresolved); // Throws
                Set::copy_construct(addr_of_mut!((*this).set), &self.set);
            })
            .into_raw() // Throws
        }
    }

    /// `is_attached()`
    fn attached(&self) -> bool {
        self.inner_base().is_attached(CollectionType::Set)
    }

    fn target_table_key(&self) -> u32 {
        let table = self.inner_base().target_table(); // Throws
        // SAFETY: the target table is alive as long as the set is used.
        unsafe { Table::from_ref(&table) }.key()
    }

    /// `get_any(ndx)`: a typed link to the target table.
    fn get_any(&self, ndx: usize) -> M {
        self.update_if_needed(); // Throws
        let key = self.set.get(self.base.unresolved.to_real(ndx)); // Throws
        Mixed::from_link(ObjLink::new(key, self.target_table_key())) // Throws
    }

    /// `find_any(value)`
    fn find_any(&self, value: &M) -> usize {
        if value.is_null() {
            return usize::MAX;
        }
        if value.is_type(data_type::LINK) {
            return self.find(value.int_val()); // Throws
        }
        if value.is_type(data_type::TYPED_LINK) {
            let link = value.link();
            if link.table == self.target_table_key() {
                return self.find(link.key); // Throws
            }
        }
        usize::MAX
    }

    /// The pair of an insertion into the inner set, with the links found again if it inserted.
    fn inserted(&self, Pair { ndx, ok }: Pair) -> Pair {
        if ok {
            self.update_unresolved(); // Throws
        }
        Pair { ndx: self.base.unresolved.to_virtual(ndx), ok }
    }

    /// The pair of an erasure from the inner set, with the links found again if it erased.
    fn erased(&self, Pair { ndx, ok }: Pair) -> Pair {
        if !ok {
            return Pair { ndx, ok };
        }
        self.update_unresolved(); // Throws
        Pair { ndx: self.base.unresolved.to_virtual(ndx), ok }
    }

    /// `min` or `max` of the inner set, with a virtual index.
    fn extreme(&self, ndx: Option<&mut usize>, f: impl FnOnce(&Set<crate::lst::KeyE>, Option<&mut usize>) -> OptM) -> OptM {
        self.update_if_needed(); // Throws
        let mut found = usize::MAX;
        let value = f(&self.set, Some(&mut found)); // Throws
        if let (true, Some(ndx)) = (found != usize::MAX, ndx) {
            *ndx = self.base.unresolved.to_virtual(found);
        }
        value
    }

    /// `sort(indices, ascending)`, without the unresolved links.
    fn sort_virtual(&self, indices: &mut StdVec<usize>, ascending: bool) {
        self.update_if_needed(); // Throws
        // The inner set only fills the indices, so the real input indices do not matter.
        self.set.sort(indices, ascending); // Throws
        let unresolved = &self.base.unresolved;
        if unresolved.len() != 0 {
            let slice = indices.as_mut_slice();
            let mut kept = 0;
            for i in 0..slice.len() {
                if !unresolved.has_real(slice[i]) {
                    slice[kept] = slice[i];
                    kept += 1;
                }
            }
            indices.truncate(kept);
        }
        for ndx in indices.as_mut_slice() {
            *ndx = unresolved.to_virtual(*ndx);
        }
    }

    /// `ObjCollectionBase::get_dependencies(versions)`
    fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>) {
        if self.attached() {
            let table: TableRef = self.inner_base().obj_table();
            // SAFETY: an attached set has an owner with a table that is alive.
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

/// `delete this`, for a set from `operator new` that is not used again. Use in an `unsafe` block.
macro_rules! delete_set {
    ($this:expr) => {{
        let this: *mut LnkSet = $this;
        LnkSet::destroy(this);
        operator_delete(this.cast(), L::LnkSet_SIZE);
    }};
}

/// The set whose `ObjList` base is at `$this`. Use in an `unsafe` block, for a pointer from C++.
macro_rules! from_obj_list {
    ($this:expr) => {
        LnkSet::from_ptr($this.sub(OBJ_LIST))
    };
}

// --- LnkSet --------------------------------------------------------------------------------------

export!("_ZN5realm6LnkSetD1Ev", unsafe fn(this: *mut LnkSet) {
    // SAFETY: C++ destroys the set once.
    unsafe { LnkSet::destroy(this) }
});
export!("_ZN5realm6LnkSetD0Ev", unsafe fn(this: *mut LnkSet) {
    // SAFETY: C++ deletes the set once, and allocated it.
    unsafe { delete_set!(this) }
});
export!("_ZThn16_N5realm6LnkSetD1Ev", unsafe fn(this: *mut u8) {
    // SAFETY: C++ destroys the set of this `ObjList` once.
    unsafe { LnkSet::destroy(this.sub(OBJ_LIST).cast()) }
});
export!("_ZThn16_N5realm6LnkSetD0Ev", unsafe fn(this: *mut u8) {
    // SAFETY: C++ deletes the set of this `ObjList` once, and allocated it.
    unsafe { delete_set!(this.sub(OBJ_LIST).cast()) }
});
export!("_ZNK5realm6LnkSet4sizeEv", fn(this: &LnkSet) -> usize { this.len() });
export!("_ZThn16_NK5realm6LnkSet4sizeEv", unsafe fn(this: *const u8) -> usize {
    // SAFETY: C++ passes the `ObjList` of a set.
    unsafe { from_obj_list!(this) }.len() // Throws
});
export!("_ZNK5realm6LnkSet7get_keyEm", fn(this: &LnkSet, ndx: usize) -> i64 { this.get(ndx) });
export!("_ZThn16_NK5realm6LnkSet7get_keyEm", unsafe fn(this: *const u8, ndx: usize) -> i64 {
    // SAFETY: C++ passes the `ObjList` of a set.
    unsafe { from_obj_list!(this) }.get(ndx) // Throws
});
export!("_ZNK5realm6LnkSet10get_objectEm", fn(this: &LnkSet, ndx: usize) -> Obj { this.object(ndx) });
export!("_ZThn16_NK5realm6LnkSet10get_objectEm", unsafe fn(this: *const u8, ndx: usize) -> Obj {
    // SAFETY: C++ passes the `ObjList` of a set.
    unsafe { from_obj_list!(this) }.object(ndx) // Throws
});
export!("_ZNK5realm6LnkSet7is_nullEm", fn(this: &LnkSet, ndx: usize) -> bool {
    this.update_if_needed(); // Throws
    this.set.is_null(this.base.unresolved.to_real(ndx)) // Throws
});
export!("_ZNK5realm6LnkSet7get_anyEm", fn(this: &LnkSet, ndx: usize) -> M { this.get_any(ndx) });
export!("_ZN5realm6LnkSet5clearEv", fn(this: &LnkSet) {
    this.set.clear(); // Throws
    this.base.unresolved.clear();
});
export!("_ZNK5realm6LnkSet3minEPm", fn(this: &LnkSet, ndx: Option<&mut usize>) -> OptM {
    this.extreme(ndx, |set, found| set.min(found)) // Throws
});
export!("_ZNK5realm6LnkSet3maxEPm", fn(this: &LnkSet, ndx: Option<&mut usize>) -> OptM {
    this.extreme(ndx, |set, found| set.max(found)) // Throws
});
export!("_ZNK5realm6LnkSet3sumEPm", noexcept fn(_this: &LnkSet, _cnt: *mut usize) -> OptM { not_implemented(946) });
export!("_ZNK5realm6LnkSet3avgEPm", noexcept fn(_this: &LnkSet, _cnt: *mut usize) -> OptM { not_implemented(952) });
export!("_ZNK5realm6LnkSet4sortERSt6vectorImSaImEEb",
    fn(this: &LnkSet, indices: &mut StdVec<usize>, ascending: u32) {
        // GCC leaves the upper bits of narrow argument registers undefined.
        this.sort_virtual(indices, ascending as u8 != 0) // Throws
    }
);
// A set has no duplicates, so this only sorts. The default is ascending.
export!("_ZNK5realm6LnkSet8distinctERSt6vectorImSaImEESt8optionalIbE",
    fn(this: &LnkSet, indices: &mut StdVec<usize>, order: OptBoolArg) {
        this.sort_virtual(indices, !order.e || order.v != 0) // Throws
    }
);
// The results are `unique_ptr` and `shared_ptr`, which are returned in memory.
export!("_ZNK5realm6LnkSet16clone_collectionEv",
    fn(result: &mut MaybeUninit<[*mut u8; 2]>, this: &LnkSet) -> *mut u8 {
        let copy = Owner { collection: this.clone_linkset().cast(), delete: |set| {
            // SAFETY: the owner has the only pointer to the set.
            unsafe { delete_set!(set.cast()) }
        } }; // Throws
        core::ptr::from_mut(result.write(copy.into_shared(&raw const SP_DELETER_VTABLE))).cast() // Throws
    }
);
export!("_ZNK5realm6LnkSet5cloneEv", fn(result: &mut MaybeUninit<*mut LnkSet>, this: &LnkSet) -> *mut u8 {
    core::ptr::from_mut(result.write(this.clone_linkset())).cast() // Throws
});
export!("_ZNK5realm6LnkSet14clone_obj_listEv", fn(result: &mut MaybeUninit<*mut u8>, this: &LnkSet) -> *mut u8 {
    let copy = this.clone_linkset(); // Throws
    core::ptr::from_mut(result.write(copy.cast::<u8>().wrapping_add(OBJ_LIST))).cast()
});
export!("_ZThn16_NK5realm6LnkSet14clone_obj_listEv",
    unsafe fn(result: &mut MaybeUninit<*mut u8>, this: *const u8) -> *mut u8 {
        // SAFETY: C++ passes the `ObjList` of a set.
        let copy = unsafe { from_obj_list!(this) }.clone_linkset(); // Throws
        core::ptr::from_mut(result.write(copy.cast::<u8>().wrapping_add(OBJ_LIST))).cast()
    }
);
export!("_ZNK5realm6LnkSet7get_objEv", noexcept fn(this: &LnkSet) -> *const Obj { this.obj() });
export!("_ZNK5realm6LnkSet11is_attachedEv", noexcept fn(this: &LnkSet) -> bool { this.attached() });
export!("_ZNK5realm6LnkSet11has_changedEv", noexcept fn(this: &LnkSet) -> bool { this.set.has_changed() });
export!("_ZNK5realm6LnkSet11get_col_keyEv", noexcept fn(this: &LnkSet) -> i64 { this.col_key() });
export!("_ZNK5realm6LnkSet19get_collection_typeEv", noexcept fn(_this: &LnkSet) -> CollectionType {
    CollectionType::Set
});
export!("_ZNK5realm6LnkSet8get_pathEv", noexcept fn(this: &LnkSet) -> FullPath { this.inner_base().path() });
export!("_ZNK5realm6LnkSet14get_short_pathEv", noexcept fn(this: &LnkSet) -> Path {
    this.inner_base().short_path()
});
export!("_ZNK5realm6LnkSet15get_stable_pathEv", noexcept fn(this: &LnkSet) -> LocalVec<u64> {
    this.inner_base().stable_path()
});
export!("_ZN5realm6LnkSet9set_ownerERKNS_3ObjENS_6ColKeyE", unsafe fn(this: *mut LnkSet, owner: &Obj, col: i64) {
    // SAFETY: C++ passes a set.
    unsafe { CollectionBaseImpl::set_owner(&raw mut (*this).set.base, owner, col) } // Throws
});
export!("_ZN5realm6LnkSet9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE",
    unsafe fn(this: *mut LnkSet, parent: &mut SharedPtr, index: u64) {
        // SAFETY: C++ passes a set, and a parent that is not null.
        unsafe {
            let parent = core::mem::replace(parent, SharedPtr::null());
            CollectionBaseImpl::set_owner_parent(&raw mut (*this).set.base, parent, index) // Throws
        }
    }
);
export!("_ZNK5realm6LnkSet8find_anyENS_5MixedE", fn(this: &LnkSet, value: M) -> usize { this.find_any(&value) });
export!("_ZN5realm6LnkSet11insert_nullEv", fn(this: &LnkSet) -> Pair {
    this.update_if_needed(); // Throws
    this.inserted(this.set.insert_null()) // Throws
});
export!("_ZN5realm6LnkSet10erase_nullEv", fn(this: &LnkSet) -> Pair {
    this.update_if_needed(); // Throws
    this.erased(this.set.erase_null()) // Throws
});
export!("_ZN5realm6LnkSet10insert_anyENS_5MixedE", unsafe fn(this: &LnkSet, value: M) -> Pair {
    this.update_if_needed(); // Throws
    // SAFETY: C++ passes a valid value.
    this.inserted(unsafe { this.set.insert_any(value) }) // Throws
});
// The header does not update the set first here.
export!("_ZN5realm6LnkSet9erase_anyENS_5MixedE", unsafe fn(this: &LnkSet, value: M) -> Pair {
    // SAFETY: C++ passes a valid value.
    this.erased(unsafe { this.set.erase_any(value) }) // Throws
});
export!("_ZNK5realm6LnkSet19do_update_if_neededEv", fn(this: &LnkSet) -> UpdateStatus {
    this.set.update_if_needed() // Throws
});
export!("_ZNK5realm6LnkSet16get_mutable_treeEv", noexcept fn(this: &LnkSet) -> *mut u8 { this.set.tree_ptr() });

// --- ObjCollectionBase<SetBase> ------------------------------------------------------------------

/// `matches(other)`: whether the owner and the column are the same. `$other` is an `ObjList` from
/// C++. Use in an `unsafe` block.
macro_rules! matches {
    ($this:expr, $other:expr) => {{
        type OwningObj = unsafe extern "C-unwind" fn(*const u8) -> Obj;
        type OwningColKey = unsafe extern "C-unwind" fn(*const u8) -> i64;
        let (this, other): (&LnkSet, *const u8) = ($this, $other);
        let key = this.owning_obj().key;
        let object = vtable_fn::<OwningObj>(other, L::ObjList_get_owning_obj_VSLOT)(other); // Throws
        key == object.key && {
            let col = vtable_fn::<OwningColKey>(other, L::ObjList_get_owning_col_key_VSLOT)(other); // Throws
            this.col_key() == col
        }
    }};
}

export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE16get_dependenciesERNS_13TableVersionsE",
    fn(this: &LnkSet, versions: &mut StdVec<[u64; 2]>) { this.add_dependencies(versions) }
);
export!("_ZThn16_NK5realm17ObjCollectionBaseINS_7SetBaseEE16get_dependenciesERNS_13TableVersionsE",
    unsafe fn(this: *const u8, versions: &mut StdVec<[u64; 2]>) {
        // SAFETY: C++ passes the `ObjList` of a set.
        unsafe { from_obj_list!(this) }.add_dependencies(versions) // Throws
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE14sync_if_neededEv", fn(this: &LnkSet) {
    this.update_if_needed(); // Throws
});
export!("_ZThn16_NK5realm17ObjCollectionBaseINS_7SetBaseEE14sync_if_neededEv", unsafe fn(this: *const u8) {
    // SAFETY: C++ passes the `ObjList` of a set.
    unsafe { from_obj_list!(this) }.update_if_needed(); // Throws
});
export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE10is_in_syncEv", noexcept fn(_this: *const u8) -> bool { true });
export!("_ZThn16_NK5realm17ObjCollectionBaseINS_7SetBaseEE10is_in_syncEv",
    noexcept fn(_this: *const u8) -> bool { true }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE16get_target_tableEv", fn(this: &LnkSet) -> TableRef {
    this.inner_base().target_table() // Throws
});
export!("_ZThn16_NK5realm17ObjCollectionBaseINS_7SetBaseEE16get_target_tableEv",
    unsafe fn(this: *const u8) -> TableRef {
        // SAFETY: C++ passes the `ObjList` of a set.
        unsafe { from_obj_list!(this) }.inner_base().target_table() // Throws
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE17clone_as_obj_listEv",
    fn(result: &mut MaybeUninit<*mut u8>, this: &LnkSet) -> *mut u8 {
        let copy = this.clone_linkset(); // Throws
        core::ptr::from_mut(result.write(copy.cast::<u8>().wrapping_add(OBJ_LIST))).cast()
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE14get_owning_objEv", fn(this: &LnkSet) -> Obj {
    this.owning_obj()
});
export!("_ZThn16_NK5realm17ObjCollectionBaseINS_7SetBaseEE14get_owning_objEv", unsafe fn(this: *const u8) -> Obj {
    // SAFETY: C++ passes the `ObjList` of a set.
    unsafe { from_obj_list!(this) }.owning_obj()
});
export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE18get_owning_col_keyEv", fn(this: &LnkSet) -> i64 {
    this.col_key()
});
export!("_ZThn16_NK5realm17ObjCollectionBaseINS_7SetBaseEE18get_owning_col_keyEv",
    unsafe fn(this: *const u8) -> i64 {
        // SAFETY: C++ passes the `ObjList` of a set.
        unsafe { from_obj_list!(this) }.col_key()
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_7SetBaseEE7matchesERKNS_7ObjListE",
    unsafe fn(this: &LnkSet, other: *const u8) -> bool {
        // SAFETY: C++ passes an `ObjList`. The slots have these signatures.
        unsafe { matches!(this, other) }
    }
);
export!("_ZThn16_NK5realm17ObjCollectionBaseINS_7SetBaseEE7matchesERKNS_7ObjListE",
    unsafe fn(this: *const u8, other: *const u8) -> bool {
        // SAFETY: C++ passes the `ObjList` of a set, and another `ObjList`. The slots have these
        // signatures.
        unsafe { matches!(from_obj_list!(this), other) }
    }
);

// --- _Sp_counted_deleter<LnkSet*, default_delete<LnkSet>>, of `clone_collection()` ----------------

export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkSetESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv", unsafe fn(this: &SpDeleter) {
    // SAFETY: the block owns the set, and C++ calls this once.
    unsafe {
        if !this.object.is_null() {
            delete_set!(this.object.cast())
        }
    }
});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkSetESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev", noexcept fn(_this: *mut u8) {});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkSetESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev", noexcept fn(_this: *mut u8) {});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkSetESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev", unsafe noexcept fn(this: *mut SpDeleter) {
    // SAFETY: C++ frees the block once.
    unsafe { SpDeleter::free(this) }
});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkSetESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv", unsafe noexcept fn(this: *mut SpDeleter) {
    // SAFETY: C++ frees the block once.
    unsafe { SpDeleter::free(this) }
});
export!("_ZNSt19_Sp_counted_deleterIPN5realm6LnkSetESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info", unsafe noexcept fn(this: &SpDeleter, type_info: *const u8) -> *mut u8 {
    // SAFETY: C++ passes a `std::type_info`. The other name is a string.
    unsafe { this.get_deleter(type_info, (&raw const DEFAULT_DELETE_NAME).cast()) }
});
