//! `DictionaryLinkValues`: a dictionary of links as a collection of objects, for a query or a view.
//!
//! It is the only class that is derived from `ObjCollectionBase<CollectionBase>`. So the members of
//! that base, which C++ calls through the vtable, know here what they work on.

use core::cell::Cell;
use core::mem::{offset_of, MaybeUninit};
use core::ptr::addr_of_mut;

use super::Dictionary;
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection::base::{CollectionType, UpdateStatus};
use crate::collection::collection_d2;
use crate::collection_parent::set_t::{sp_fn, OptBoolArg};
use crate::collection_parent::{OptM, Owner, SpDeleter};
use crate::cxx::operator_delete;
use crate::libstdcxx::{CxxBox, LocalVec, StdVec, VecCell};
use crate::obj::{is_valid, Obj};
use crate::obj_list::obj_list_d2;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::types::{data_type, Mixed, TableRef};

const VPTR: usize = 0x10;
const OBJ_LIST_VPTR: usize = 0x188;
/// Where the vtable of `ObjCollectionBase<CollectionBase>` has that of its `ObjList` base.
const BASE_OBJ_LIST_VPTR: usize = 0x170;
const NULL_KEY: i64 = -1;

extern "C" {
    #[link_name = "_ZTVN5realm20DictionaryLinkValuesE"]
    static VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm17ObjCollectionBaseINS_14CollectionBaseEEE"]
    static OBJ_COLLECTION_BASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static SP_DELETER_VTABLE: [*const u8; 0];
}

/// The address point at this offset.
fn vptr(vtable: *const [*const u8; 0], offset: usize) -> *const u8 {
    vtable.cast::<u8>().wrapping_add(offset)
}

/// A C++ `DictionaryLinkValues`. A reference to one makes the promises of a [`Dictionary`].
#[repr(C)]
pub(crate) struct DictionaryLinkValues {
    vptr: Cell<*const u8>,
    /// The base `ObjList`.
    obj_list_vptr: Cell<*const u8>,
    /// Always empty: a dictionary shows its unresolved links as null.
    unresolved: VecCell<usize>,
    source: Dictionary,
}
const _: () = {
    assert!(size_of::<DictionaryLinkValues>() == L::DictionaryLinkValues_SIZE);
    assert!(offset_of!(DictionaryLinkValues, obj_list_vptr) == L::DictionaryLinkValues_OBJLIST_BASE);
    assert!(offset_of!(DictionaryLinkValues, unresolved) == L::DictionaryLinkValues_m_unresolved);
    assert!(offset_of!(DictionaryLinkValues, source) == L::DictionaryLinkValues_m_source);
};

impl DictionaryLinkValues {
    /// Constructs all but the source.
    ///
    /// # Safety
    /// `this` must be writable, and stay in place.
    unsafe fn construct_bases(this: *mut Self) -> *mut Dictionary {
        // SAFETY: same contract.
        unsafe {
            addr_of_mut!((*this).vptr).write(Cell::new(vptr(&raw const VTABLE, VPTR)));
            addr_of_mut!((*this).obj_list_vptr).write(Cell::new(vptr(&raw const VTABLE, OBJ_LIST_VPTR)));
            addr_of_mut!((*this).unresolved).write(VecCell::new());
            addr_of_mut!((*this).source)
        }
    }

    /// `DictionaryLinkValues(source)`
    ///
    /// # Safety
    /// As for [`construct_bases`](Self::construct_bases).
    unsafe fn construct(this: *mut Self, source: &Dictionary) {
        // SAFETY: same contract.
        unsafe { Dictionary::copy_construct(Self::construct_bases(this), source) }
    }

    /// `DictionaryLinkValues(obj, col_key)`. If this throws, there is nothing to destroy.
    ///
    /// # Safety
    /// As for [`construct_bases`](Self::construct_bases).
    unsafe fn construct_with_owner(this: *mut Self, owner: &Obj, col: i64) {
        // SAFETY: same contract.
        unsafe { Dictionary::construct_with_owner(Self::construct_bases(this), owner, col) } // Throws
    }

    /// The destructor.
    ///
    /// # Safety
    /// `this` must be constructed. It is not used again.
    unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. Each vptr is that of the class whose destructor runs.
        unsafe {
            (*this).vptr.set(vptr(&raw const VTABLE, VPTR));
            (*this).obj_list_vptr.set(vptr(&raw const VTABLE, OBJ_LIST_VPTR));
            Dictionary::destroy(addr_of_mut!((*this).source));
            (*this).vptr.set(vptr(&raw const OBJ_COLLECTION_BASE_VTABLE, VPTR));
            (*this).obj_list_vptr.set(vptr(&raw const OBJ_COLLECTION_BASE_VTABLE, BASE_OBJ_LIST_VPTR));
            (*this).unresolved.free();
            obj_list_d2(addr_of_mut!((*this).obj_list_vptr).cast());
            (*this).vptr.set(vptr(&raw const COLLECTION_BASE_VTABLE, VPTR));
            collection_d2(this.cast());
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// As for [`destroy`](Self::destroy). It must be from `operator new`.
    unsafe fn delete(this: *mut u8) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this.cast());
            operator_delete(this, size_of::<Self>());
        }
    }

    /// `new DictionaryLinkValues(source)`, which the caller owns.
    pub(super) fn new_unique(source: &Dictionary) -> *mut Self {
        // SAFETY: this constructs one.
        unsafe { CxxBox::construct(|this| Self::construct(this, source)).into_raw() } // Throws
    }

    /// The `ObjList` base.
    pub(super) fn obj_list(this: *mut Self) -> *mut u8 {
        this.cast::<u8>().wrapping_add(offset_of!(Self, obj_list_vptr))
    }

    /// `clone_collection()`
    fn clone_shared(&self) -> [*mut u8; 2] {
        let copy = Owner { collection: Self::new_unique(&self.source).cast(), delete: Self::delete }; // Throws
        copy.into_shared(&raw const SP_DELETER_VTABLE) // Throws
    }

    /// `get_key(ndx)`: null if the value is not a link.
    fn key(&self, ndx: usize) -> i64 {
        let value = self.source.get_any(ndx); // Throws
        if value.is_type(data_type::LINK) || value.is_type(data_type::TYPED_LINK) {
            value.int_val()
        } else {
            NULL_KEY
        }
    }

    fn owner(&self) -> &Obj {
        // SAFETY: the object of the source is a plain value, and nothing changes it now.
        unsafe { &*self.source.base().obj() }
    }

    /// `get_dependencies(versions)`: adds the key and the content version of the table.
    fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>) {
        // SAFETY: the object is constructed.
        if unsafe { is_valid(self.source.base().obj()) } {
            // SAFETY: a valid object has a table that is alive.
            let table = unsafe { Table::from_ref(&self.owner().table_ref()) }; // Throws
            versions.push([table.key().into(), table.content_version()]); // Throws
        }
    }

    /// `matches(other)`: whether the owner and the column are the same.
    ///
    /// # Safety
    /// `other` must be an `ObjList`.
    unsafe fn matches(&self, other: *const u8) -> bool {
        type OwningObj = unsafe extern "C-unwind" fn(*const u8) -> Obj;
        type OwningColKey = unsafe extern "C-unwind" fn(*const u8) -> i64;
        // SAFETY: same contract. The slots have these signatures.
        unsafe {
            let object = vtable_fn::<OwningObj>(other, L::ObjList_get_owning_obj_VSLOT)(other); // Throws
            if self.owner().key != object.key {
                return false;
            }
            let col = vtable_fn::<OwningColKey>(other, L::ObjList_get_owning_col_key_VSLOT)(other); // Throws
            self.source.base().col_key() == col
        }
    }
}

// ---------------------------------------------------------------------------
// Exports

/// Exports a constructor under both of its names.
macro_rules! constructor {
    ($c1:literal, $c2:literal, fn($this:ident: $T:ty $(, $arg:ident: $A:ty)*) $body:block) => {
        export!($c1, unsafe fn($this: $T $(, $arg: $A)*) $body);
        export!($c2, unsafe fn($this: $T $(, $arg: $A)*) $body);
    };
}
constructor!(
    "_ZN5realm20DictionaryLinkValuesC1ERKNS_10DictionaryE", "_ZN5realm20DictionaryLinkValuesC2ERKNS_10DictionaryE",
    fn(this: *mut DictionaryLinkValues, source: &Dictionary) {
        // SAFETY: C++ passes memory for one.
        unsafe { DictionaryLinkValues::construct(this, source) }
    }
);
constructor!(
    "_ZN5realm20DictionaryLinkValuesC1ERKNS_3ObjENS_6ColKeyE", "_ZN5realm20DictionaryLinkValuesC2ERKNS_3ObjENS_6ColKeyE",
    fn(this: *mut DictionaryLinkValues, owner: &Obj, col: i64) {
        // SAFETY: C++ passes memory for one.
        unsafe { DictionaryLinkValues::construct_with_owner(this, owner, col) }
    }
);
constructor!(
    "_ZN5realm20DictionaryLinkValuesD1Ev", "_ZN5realm20DictionaryLinkValuesD2Ev",
    fn(this: *mut DictionaryLinkValues) {
        // SAFETY: C++ destroys it once.
        unsafe { DictionaryLinkValues::destroy(this) }
    }
);
export!("_ZN5realm20DictionaryLinkValuesD0Ev", unsafe fn(this: *mut u8) {
    // SAFETY: C++ deletes it once, and has allocated it.
    unsafe { DictionaryLinkValues::delete(this) }
});

export!("_ZNK5realm20DictionaryLinkValues4sizeEv", fn(this: &DictionaryLinkValues) -> usize { this.source.len() });
export!("_ZNK5realm20DictionaryLinkValues7is_nullEm", fn(this: &DictionaryLinkValues, ndx: usize) -> bool {
    this.source.get_any(ndx).is_null()
});
export!("_ZNK5realm20DictionaryLinkValues7get_anyEm", fn(this: &DictionaryLinkValues, ndx: usize) -> Mixed {
    this.source.get_any(ndx)
});
export!("_ZN5realm20DictionaryLinkValues5clearEv", fn(this: &DictionaryLinkValues) { this.source.clear() });
export!("_ZNK5realm20DictionaryLinkValues3minEPm",
    fn(this: &DictionaryLinkValues, ndx: Option<&mut usize>) -> OptM { this.source.min_max(ndx, false).into() }
);
export!("_ZNK5realm20DictionaryLinkValues3maxEPm",
    fn(this: &DictionaryLinkValues, ndx: Option<&mut usize>) -> OptM { this.source.min_max(ndx, true).into() }
);
export!("_ZNK5realm20DictionaryLinkValues3sumEPm",
    fn(this: &DictionaryLinkValues, count: Option<&mut usize>) -> OptM { this.source.sum(count).into() }
);
export!("_ZNK5realm20DictionaryLinkValues3avgEPm",
    fn(this: &DictionaryLinkValues, count: Option<&mut usize>) -> OptM { this.source.avg(count).into() }
);
export!("_ZNK5realm20DictionaryLinkValues4sortERSt6vectorImSaImEEb",
    fn(this: &DictionaryLinkValues, indices: &mut StdVec<usize>, ascending: u32) {
        // GCC leaves the upper bits of narrow argument registers undefined.
        this.source.sort(indices, ascending as u8 != 0)
    }
);
export!("_ZNK5realm20DictionaryLinkValues8distinctERSt6vectorImSaImEESt8optionalIbE",
    fn(this: &DictionaryLinkValues, indices: &mut StdVec<usize>, order: OptBoolArg) {
        this.source.distinct(indices, order)
    }
);
export!("_ZNK5realm20DictionaryLinkValues8find_anyENS_5MixedE",
    unsafe fn(this: &DictionaryLinkValues, value: Mixed) -> usize {
        // SAFETY: C++ passes a valid value.
        unsafe { this.source.find_first(value) }.unwrap_or(usize::MAX)
    }
);
export!("_ZNK5realm20DictionaryLinkValues7get_objEv", noexcept fn(this: &DictionaryLinkValues) -> *const Obj {
    this.source.base().obj()
});
export!("_ZNK5realm20DictionaryLinkValues11get_col_keyEv", noexcept fn(this: &DictionaryLinkValues) -> i64 {
    this.source.base().col_key()
});
export!("_ZNK5realm20DictionaryLinkValues11has_changedEv", fn(this: &DictionaryLinkValues) -> bool {
    this.source.base.has_changed()
});
export!("_ZNK5realm20DictionaryLinkValues19get_collection_typeEv",
    noexcept fn(_this: &DictionaryLinkValues) -> CollectionType { CollectionType::List }
);
export!("_ZNK5realm20DictionaryLinkValues19do_update_if_neededEv",
    fn(this: &DictionaryLinkValues) -> UpdateStatus { this.source.update_if_needed() }
);
export!("_ZNK5realm20DictionaryLinkValues16get_mutable_treeEv", noexcept fn(_this: &DictionaryLinkValues) -> *mut u8 {
    core::ptr::null_mut()
});
export!("_ZN5realm20DictionaryLinkValues9set_ownerERKNS_3ObjENS_6ColKeyE",
    unsafe fn(this: *mut DictionaryLinkValues, owner: &Obj, col: i64) {
        // SAFETY: C++ passes one that is constructed.
        unsafe { Dictionary::set_owner(addr_of_mut!((*this).source), owner, col) }
    }
);
export!("_ZN5realm20DictionaryLinkValues9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE",
    unsafe fn(this: *mut DictionaryLinkValues, parent: &mut SharedPtr, index: u64) {
        let parent = core::mem::replace(parent, SharedPtr::null());
        // SAFETY: C++ passes one that is constructed, and a parent that is not null.
        unsafe { Dictionary::set_owner_parent(addr_of_mut!((*this).source), parent, index) }
    }
);
export!("_ZNK5realm20DictionaryLinkValues8get_pathEv", fn(this: &DictionaryLinkValues) -> FullPath {
    this.source.base().path()
});
export!("_ZNK5realm20DictionaryLinkValues14get_short_pathEv", fn(this: &DictionaryLinkValues) -> Path {
    this.source.base().short_path()
});
export!("_ZNK5realm20DictionaryLinkValues15get_stable_pathEv", fn(this: &DictionaryLinkValues) -> LocalVec<u64> {
    this.source.base().stable_path()
});
export!("_ZNK5realm20DictionaryLinkValues7get_keyEm", fn(this: &DictionaryLinkValues, ndx: usize) -> i64 {
    this.key(ndx)
});
export!("_ZNK5realm20DictionaryLinkValues10get_objectEm", fn(this: &DictionaryLinkValues, ndx: usize) -> Obj {
    this.source.linked_object(&this.source.get_any(ndx))
});
export!("_ZNK5realm20DictionaryLinkValues14clone_obj_listEv",
    fn(result: &mut MaybeUninit<*mut u8>, this: &DictionaryLinkValues) -> *mut u8 {
        let copy = DictionaryLinkValues::new_unique(&this.source);
        core::ptr::from_mut(result.write(DictionaryLinkValues::obj_list(copy))).cast()
    }
);
export!("_ZNK5realm20DictionaryLinkValues16clone_collectionEv",
    fn(result: &mut MaybeUninit<[*mut u8; 2]>, this: &DictionaryLinkValues) -> *mut u8 {
        core::ptr::from_mut(result.write(this.clone_shared())).cast()
    }
);

// ObjCollectionBase<CollectionBase>
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE16get_dependenciesERNS_13TableVersionsE",
    fn(this: &DictionaryLinkValues, versions: &mut StdVec<[u64; 2]>) { this.add_dependencies(versions) }
);
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE14sync_if_neededEv", fn(this: &DictionaryLinkValues) {
    this.source.update_if_needed();
});
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE10is_in_syncEv",
    noexcept fn(_this: &DictionaryLinkValues) -> bool { true }
);
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE17clone_as_obj_listEv",
    fn(result: &mut MaybeUninit<*mut u8>, this: &DictionaryLinkValues) -> *mut u8 {
        let copy = DictionaryLinkValues::new_unique(&this.source);
        core::ptr::from_mut(result.write(DictionaryLinkValues::obj_list(copy))).cast()
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE16get_target_tableEv",
    fn(this: &DictionaryLinkValues) -> TableRef { this.source.base().target_table() }
);
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE7matchesERKNS_7ObjListE",
    unsafe fn(this: &DictionaryLinkValues, other: *const u8) -> bool {
        // SAFETY: C++ passes such a list.
        unsafe { this.matches(other) }
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE14get_owning_objEv",
    unsafe fn(this: &DictionaryLinkValues) -> Obj {
        // SAFETY: this reads the object, which is a plain value.
        unsafe { this.source.base().obj().read() }
    }
);
export!("_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE18get_owning_col_keyEv",
    fn(this: &DictionaryLinkValues) -> i64 { this.source.base().col_key() }
);

/// Exports a member of the block for a `unique_ptr`: `_Sp_counted_deleter<DictionaryLinkValues*, ..>`.
macro_rules! sp_deleter_fn {
    ($member:ident, $name:literal) => {
        sp_fn!(MixE, $member, $name, "_ZTSSt14default_deleteIN5realm20DictionaryLinkValuesEE");
    };
}
export!("_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    unsafe fn(this: &SpDeleter) {
        if !this.object.is_null() {
            // SAFETY: the block owns the object, and C++ calls this once.
            unsafe { DictionaryLinkValues::delete(this.object) }
        }
    }
);
sp_deleter_fn!(destroy, "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv");
sp_deleter_fn!(d1, "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev");
sp_deleter_fn!(d1, "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev");
sp_deleter_fn!(d0, "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev");
sp_deleter_fn!(get_deleter, "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info");
