//! The inline virtuals of `Collection` and `CollectionBase` (collection.hpp) and of
//! `ObjCollectionParent` (obj.hpp). thread_safe_reference.cpp.o was the last C++ object to define
//! them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::MaybeUninit;

use super::{CollectionBase, CollectionType, ObjCollectionParent};
use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection_parent::collection_parent_d2;
use crate::cxx::operator_delete;
use crate::error_codes::code;
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::path_element::{FullPath, Path, PathElement};
use crate::throw::{throw, Class};
use crate::types::{FunctionRef, StringData, TableRef};

// --- Collection ----------------------------------------------------------------------------------

export!("_ZN5realm10Collection17insert_collectionERKNS_11PathElementENS_14CollectionTypeE",
    fn(_this: *mut u8, _element: &PathElement, _collection_type: CollectionType) {
        throw(Class::IllegalOperation, code::IllegalOperation, b"insert_collection is not legal on this collection type")
    }
);
export!("_ZN5realm10Collection14set_collectionERKNS_11PathElementENS_14CollectionTypeE",
    fn(_this: *mut u8, _element: &PathElement, _collection_type: CollectionType) {
        throw(Class::IllegalOperation, code::IllegalOperation, b"set_collection is not legal on this collection type")
    }
);
export!("_ZNK5realm10Collection7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE",
    fn(_this: *const u8, _out: *mut u8, _mode: i32, _print_link: FunctionRef) {}
);

// --- CollectionBase ------------------------------------------------------------------------------

export!("_ZNK5realm14CollectionBase11is_attachedEv", noexcept fn(this: &CollectionBase) -> bool {
    // SAFETY: the object of a collection is constructed.
    unsafe { &*this.obj_ptr() }.is_valid()
});
export!("_ZNK5realm14CollectionBase13get_owner_keyEv", noexcept fn(this: &CollectionBase) -> i64 {
    // SAFETY: as above.
    unsafe { &*this.obj_ptr() }.key
});
export!("_ZNK5realm14CollectionBase15translate_indexEm", noexcept fn(_this: *const u8, ndx: usize) -> usize { ndx });
export!("_ZNK5realm14CollectionBase16get_path_elementEm",
    fn(result: &mut MaybeUninit<PathElement>, _this: *const u8, ndx: usize) -> *mut u8 {
        core::ptr::from_mut(result.write(PathElement::index(ndx))).cast()
    }
);
// The result is a `unique_ptr`, which is returned in memory.
export!("_ZNK5realm14CollectionBase17clone_as_obj_listEv",
    fn(result: &mut MaybeUninit<*mut u8>, _this: *const u8) -> *mut u8 {
        core::ptr::from_mut(result.write(core::ptr::null_mut())).cast()
    }
);
export!("_ZNK5realm14CollectionBase17get_property_nameEv", fn(this: &CollectionBase) -> StringData {
    this.property_name() // Throws
});
// The results are `shared_ptr`, which are returned in memory.
export!("_ZNK5realm14CollectionBase14get_dictionaryERKNS_11PathElementE",
    fn(_result: *mut u8, _this: *const u8, _element: &PathElement) -> *mut u8 {
        throw(Class::IllegalOperation, code::IllegalOperation, b"get_dictionary for this collection is not allowed")
    }
);
export!("_ZNK5realm14CollectionBase8get_listERKNS_11PathElementE",
    fn(_result: *mut u8, _this: *const u8, _element: &PathElement) -> *mut u8 {
        throw(Class::IllegalOperation, code::IllegalOperation, b"get_list for this collection is not allowed")
    }
);

// --- ObjCollectionParent: what the `Obj` does -----------------------------------------------------

impl ObjCollectionParent {
    fn object(&self) -> &Obj {
        // SAFETY: C++ does not change the object during a call that reads it.
        unsafe { &*self.obj.get() }
    }
}

export!("_ZN5realm19ObjCollectionParentD1Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ destroys the parent once. The object needs no destruction.
    unsafe { collection_parent_d2(this) }
});
export!("_ZN5realm19ObjCollectionParentD0Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ deletes the parent once, and allocated it.
    unsafe {
        collection_parent_d2(this);
        operator_delete(this, L::ObjCollectionParent_SIZE);
    }
});
export!("_ZNK5realm19ObjCollectionParent8get_pathEv", fn(this: &ObjCollectionParent) -> FullPath {
    this.object().path() // Throws
});
export!("_ZNK5realm19ObjCollectionParent14get_short_pathEv", noexcept fn(_this: *const u8) -> Path { Path::EMPTY });
export!("_ZNK5realm19ObjCollectionParent11get_col_keyEv", noexcept fn(_this: *const u8) -> i64 {
    crate::obj::COL_NULL
});
export!("_ZNK5realm19ObjCollectionParent15get_stable_pathEv", noexcept fn(_this: *const u8) -> LocalVec<u64> {
    LocalVec::new()
});
export!("_ZNK5realm19ObjCollectionParent9add_indexERSt6vectorINS_11PathElementESaIS2_EERKNS_11StableIndexE",
    fn(this: &ObjCollectionParent, path: &mut Path, index: &u64) { this.object().add_index(path, *index) }
);
export!("_ZNK5realm19ObjCollectionParent10find_indexERKNS_11StableIndexE",
    fn(_this: *const u8, _index: &u64) -> usize { usize::MAX }
);
export!("_ZNK5realm19ObjCollectionParent9get_tableEv", noexcept fn(this: &ObjCollectionParent) -> TableRef {
    this.object().table_ref()
});
export!("_ZNK5realm19ObjCollectionParent16update_if_neededEv", fn(this: &ObjCollectionParent) -> crate::obj::UpdateStatus {
    this.object().try_refresh() // Throws
});
export!("_ZNK5realm19ObjCollectionParent10get_objectEv", noexcept fn(this: &ObjCollectionParent) -> *const Obj {
    this.obj.get()
});
export!("_ZNK5realm19ObjCollectionParent14parent_versionEv", noexcept fn(this: &ObjCollectionParent) -> u32 {
    this.object().version_counter.get()
});
export!("_ZNK5realm19ObjCollectionParent18get_collection_refENS_11StableIndexENS_14CollectionTypeE",
    unsafe fn(this: &ObjCollectionParent, index: u64, collection_type: CollectionType) -> usize {
        // SAFETY: C++ passes an index from `build_index` for this object.
        unsafe { this.object().collection_ref(index, collection_type) } // Throws
    }
);
export!("_ZNK5realm19ObjCollectionParent20check_collection_refENS_11StableIndexENS_14CollectionTypeE",
    unsafe noexcept fn(this: &ObjCollectionParent, index: u64, collection_type: CollectionType) -> bool {
        // SAFETY: as for `get_collection_ref`.
        unsafe { this.object().has_collection(index, collection_type) }
    }
);
export!("_ZN5realm19ObjCollectionParent18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE",
    unsafe fn(this: &ObjCollectionParent, index: u64, r#ref: usize, collection_type: CollectionType) {
        // SAFETY: as for `get_collection_ref`, and the ref is that of such a collection.
        unsafe { this.object().set_collection_ref(index, r#ref, collection_type) } // Throws
    }
);
export!("_ZNK5realm19ObjCollectionParent22update_content_versionEv", noexcept fn(_this: *const u8) {});
