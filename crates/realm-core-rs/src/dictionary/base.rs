//! `CollectionBaseImpl<DictionaryBase>`: what a dictionary starts with.

use core::cell::Cell;
use core::ffi::CStr;
use core::mem::offset_of;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::collection::base::CollectionBase;
use crate::collection::{collection_d2, out_of_bounds};
use crate::cxx::operator_delete;
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::SharedPtr;
use crate::to_string::Ostream;
use crate::types::FunctionRef;

const VPTR: usize = 0x10;
const ARRAY_PARENT_VPTR: usize = 0x140;

extern "C" {
    fn realm_rs_dict_vt_cbi() -> *const u8;
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
}

/// `CollectionBaseImpl<DictionaryBase>`: an interface without fields, then the state. A reference to
/// one is a promise that it is constructed, and that its owner is alive if it has one.
#[repr(C)]
pub(crate) struct DictionaryBase {
    vptr: Cell<*const u8>,
    pub(super) base: CollectionBaseImpl,
}
const _: () = {
    assert!(offset_of!(DictionaryBase, base) == L::Dictionary_ARRAYPARENT_BASE);
    assert!(size_of::<DictionaryBase>() == L::Dictionary_COLLECTIONPARENT_BASE);
};

impl DictionaryBase {
    /// The base class at the start, which has only a vptr.
    pub(crate) fn collection(&self) -> &CollectionBase {
        // SAFETY: a constructed dictionary is a `CollectionBase` too, at the same address.
        unsafe { CollectionBase::from_ptr(core::ptr::from_ref(self).cast()) }
    }

    pub(super) fn new(vptr: *const u8, base: CollectionBaseImpl) -> Self {
        DictionaryBase { vptr: Cell::new(vptr), base }
    }

    pub(super) fn set_vptrs(&self, vptr: *const u8, array_parent_vptr: *const u8) {
        self.vptr.set(vptr);
        self.base.set_vptr(array_parent_vptr);
    }

    /// The destructor.
    ///
    /// # Safety
    /// `this` must be constructed. It is not used again.
    pub(super) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. Each vptr is that of the class whose destructor runs.
        unsafe {
            let vtable = realm_rs_dict_vt_cbi();
            (*this).set_vptrs(vtable.add(VPTR), vtable.add(ARRAY_PARENT_VPTR));
            CollectionBaseImpl::destroy(&raw mut (*this).base);
            (*this).vptr.set((&raw const COLLECTION_BASE_VTABLE).cast::<u8>().add(VPTR));
            collection_d2(this.cast());
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// As for [`destroy`](Self::destroy). It must be from `operator new`.
    unsafe fn delete(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            Self::destroy(this);
            operator_delete(this.cast(), size_of::<Self>());
        }
    }

    /// `validate_index(msg, ndx, size)`
    pub(super) fn validate_index(&self, msg: &CStr, ndx: usize, size: usize) {
        if ndx >= size {
            // SAFETY: this is a collection.
            unsafe { out_of_bounds(CollectionBase::from_ptr(core::ptr::from_ref(self).cast()), msg.as_ptr(), ndx, size) }
        }
    }

    /// # Safety
    /// `this` must be a `Dictionary` that is alive during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    /// The virtual `update_if_needed()`
    fn update_if_needed(&self) -> UpdateStatus {
        /// Where the vtable of this class has it.
        const UPDATE_IF_NEEDED: usize = 0x118;
        type Update = unsafe extern "C-unwind" fn(&DictionaryBase) -> UpdateStatus;
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<Update>(core::ptr::from_ref(self).cast(), UPDATE_IF_NEEDED)(self) } // Throws
    }

    /// `has_changed()`. This does not throw.
    pub(crate) fn has_changed(&self) -> bool {
        self.base.has_changed(|| {
            self.update_if_needed(); // Throws
        })
    }
}

export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE11is_attachedEv", noexcept fn(this: &DictionaryBase) -> bool {
    this.base.is_attached(CollectionType::Dictionary)
});
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE11has_changedEv", noexcept fn(this: &DictionaryBase) -> bool {
    this.has_changed()
});
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE11get_col_keyEv", noexcept fn(this: &DictionaryBase) -> i64 {
    this.base.col_key()
});
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE19get_collection_typeEv",
    noexcept fn(_this: *const u8) -> CollectionType {
        CollectionType::Dictionary
    }
);
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE7get_objEv", noexcept fn(this: &DictionaryBase) -> *const Obj {
    this.base.obj()
});
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE13get_child_refEm",
    fn(this: &DictionaryBase, _ndx: usize) -> usize {
        this.base.collection_ref(CollectionType::Dictionary) // Throws
    }
);
export!("_ZThn8_NK5realm18CollectionBaseImplINS_14DictionaryBaseEE13get_child_refEm",
    fn(this: &CollectionBaseImpl, _ndx: usize) -> usize {
        this.collection_ref(CollectionType::Dictionary) // Throws
    }
);
export!("_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEE16update_child_refEmm",
    fn(this: &DictionaryBase, _ndx: usize, r#ref: usize) {
        this.base.set_collection_ref(r#ref, CollectionType::Dictionary) // Throws
    }
);
export!("_ZThn8_N5realm18CollectionBaseImplINS_14DictionaryBaseEE16update_child_refEmm",
    fn(this: &CollectionBaseImpl, _ndx: usize, r#ref: usize) {
        this.set_collection_ref(r#ref, CollectionType::Dictionary) // Throws
    }
);
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE8get_pathEv", fn(this: &DictionaryBase) -> FullPath {
    this.base.path() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE14get_short_pathEv", fn(this: &DictionaryBase) -> Path {
    this.base.short_path() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE15get_stable_pathEv", fn(this: &DictionaryBase) -> LocalVec<u64> {
    this.base.stable_path() // Throws
});
export!("_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE",
    unsafe fn(this: *mut DictionaryBase, owner: &Obj, col: i64) {
        // SAFETY: C++ passes a dictionary.
        unsafe { CollectionBaseImpl::set_owner(&raw mut (*this).base, owner, col) } // Throws
    }
);
export!("_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEE9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE",
    unsafe fn(this: *mut DictionaryBase, parent: &mut SharedPtr, index: u64) {
        // SAFETY: C++ passes a dictionary, and a parent that is not null.
        unsafe {
            let parent = core::mem::replace(parent, SharedPtr::null());
            CollectionBaseImpl::set_owner_parent(&raw mut (*this).base, parent, index) // Throws
        }
    }
);
// `to_json(..)`, which does nothing.
export!("_ZNK5realm18CollectionBaseImplINS_14DictionaryBaseEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE",
    noexcept fn(_this: *const u8, _out: *mut Ostream, _mode: i32, _print_link: FunctionRef) {}
);
export!("_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEED1Ev", unsafe fn(this: *mut DictionaryBase) {
    // SAFETY: C++ destroys the dictionary once.
    unsafe { DictionaryBase::destroy(this) }
});
export!("_ZN5realm18CollectionBaseImplINS_14DictionaryBaseEED0Ev", unsafe fn(this: *mut DictionaryBase) {
    // SAFETY: C++ deletes the dictionary once, and has allocated it.
    unsafe { DictionaryBase::delete(this) }
});
