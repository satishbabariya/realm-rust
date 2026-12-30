//! The inline virtuals of `CollectionBaseImpl<LstBase>` (collection.hpp), which every list's vtable
//! has. thread_safe_reference.cpp.o was the last C++ object to define them.
//!
//! `this` is a `Lst<T>` or a `Lst<Mixed>`: both start with a [`ListBase`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::{ListBase, ARRAY_PARENT};
use crate::abi::array::vtable_fn;
use crate::bpt::export;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::SharedPtr;

impl ListBase {
    /// The virtual `update_if_needed()`
    fn virtual_update_if_needed(&self) -> UpdateStatus {
        /// Where the vtable of a list has it.
        const UPDATE_IF_NEEDED: usize = 0x168;
        type Update = unsafe extern "C-unwind" fn(*const u8) -> UpdateStatus;
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<Update>(self.as_ptr(), UPDATE_IF_NEEDED)(self.as_ptr()) } // Throws
    }

    /// `has_changed()`. This does not throw.
    pub(crate) fn has_changed(&self) -> bool {
        self.base.has_changed(|| {
            self.virtual_update_if_needed(); // Throws
        })
    }
}

export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE11is_attachedEv", noexcept fn(this: &ListBase) -> bool {
    this.base.is_attached(CollectionType::List)
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE11has_changedEv", noexcept fn(this: &ListBase) -> bool {
    this.has_changed()
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE11get_col_keyEv", noexcept fn(this: &ListBase) -> i64 {
    this.base.col_key()
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE19get_collection_typeEv",
    noexcept fn(_this: *const u8) -> CollectionType {
        CollectionType::List
    }
);
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE7get_objEv", noexcept fn(this: &ListBase) -> *const Obj {
    this.base.obj()
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE13get_child_refEm",
    noexcept fn(this: &ListBase, _ndx: usize) -> usize {
        this.base.collection_ref(CollectionType::List)
    }
);
export!("_ZThn8_NK5realm18CollectionBaseImplINS_7LstBaseEE13get_child_refEm",
    noexcept fn(this: &CollectionBaseImpl, _ndx: usize) -> usize {
        this.collection_ref(CollectionType::List)
    }
);
export!("_ZN5realm18CollectionBaseImplINS_7LstBaseEE16update_child_refEmm",
    fn(this: &ListBase, _ndx: usize, r#ref: usize) {
        this.base.set_collection_ref(r#ref, CollectionType::List) // Throws
    }
);
export!("_ZThn8_N5realm18CollectionBaseImplINS_7LstBaseEE16update_child_refEmm",
    fn(this: &CollectionBaseImpl, _ndx: usize, r#ref: usize) {
        this.set_collection_ref(r#ref, CollectionType::List) // Throws
    }
);
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE8get_pathEv", fn(this: &ListBase) -> FullPath {
    this.base.path() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE14get_short_pathEv", fn(this: &ListBase) -> Path {
    this.base.short_path() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7LstBaseEE15get_stable_pathEv", fn(this: &ListBase) -> LocalVec<u64> {
    this.base.stable_path() // Throws
});
export!("_ZN5realm18CollectionBaseImplINS_7LstBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE",
    unsafe fn(this: *mut ListBase, owner: &Obj, col: i64) {
        // SAFETY: C++ passes a list.
        unsafe { CollectionBaseImpl::set_owner(&raw mut (*this).base, owner, col) } // Throws
    }
);
export!("_ZN5realm18CollectionBaseImplINS_7LstBaseEE9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE",
    unsafe fn(this: *mut ListBase, parent: &mut SharedPtr, index: u64) {
        // SAFETY: C++ passes a list, and a parent that is not null.
        unsafe {
            let parent = core::mem::replace(parent, SharedPtr::null());
            CollectionBaseImpl::set_owner_parent(&raw mut (*this).base, parent, index) // Throws
        }
    }
);

const _: () = assert!(ARRAY_PARENT == 8);
