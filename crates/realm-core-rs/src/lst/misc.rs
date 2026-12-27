//! Members that list.o has a copy of, and that the archive needs from no other object:
//! `CollectionBaseImpl<DictionaryBase>`, `DummyParent`, the block of `make_shared<Dictionary>`, the
//! destructors of `BPlusTreeMixed`, and a few of libstdc++.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::offset_of;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::cxx::operator_delete;
use crate::dictionary::json::DummyParent;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::obj::Obj;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::{InPlaceBlock, SharedPtr};
use crate::types::{CascadeLink, ObjLink, TableRef};

// ---------------------------------------------------------------------------
// CollectionBaseImpl<DictionaryBase>

/// `CollectionBaseImpl<DictionaryBase>`: an interface without fields, then the state.
#[repr(C)]
pub(crate) struct DictionaryBase {
    vptr: *const u8,
    base: CollectionBaseImpl,
}
const _: () = assert!(offset_of!(DictionaryBase, base) == L::Dictionary_ARRAYPARENT_BASE);

impl DictionaryBase {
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

// ---------------------------------------------------------------------------
// DummyParent

export!("_ZN5realm11DummyParentD1Ev", unsafe noexcept fn(this: *mut DummyParent) {
    // SAFETY: C++ destroys the parent once.
    unsafe { this.drop_in_place() }
});
export!("_ZN5realm11DummyParentD2Ev", unsafe noexcept fn(this: *mut DummyParent) {
    // SAFETY: C++ destroys the parent once.
    unsafe { this.drop_in_place() }
});
export!("_ZN5realm11DummyParentD0Ev", unsafe noexcept fn(this: *mut DummyParent) {
    // SAFETY: C++ destroys the parent once, and has allocated it.
    unsafe {
        this.drop_in_place();
        operator_delete(this.cast(), size_of::<DummyParent>())
    }
});
export!("_ZN5realm11DummyParent18set_collection_refENS_11StableIndexEmNS_14CollectionTypeE",
    noexcept fn(_this: &DummyParent, _index: u64, _ref: usize, _type: u32) {}
);
export!("_ZNK5realm11DummyParent10find_indexERKNS_11StableIndexE", noexcept fn(_this: &DummyParent, _index: &u64) -> usize {
    usize::MAX
});
export!("_ZNK5realm11DummyParent10get_objectEv", noexcept fn(this: &DummyParent) -> *const Obj {
    &this.obj
});
export!("_ZNK5realm11DummyParent11get_col_keyEv", noexcept fn(_this: &DummyParent) -> i64 {
    L::ColKey_null_value
});
export!("_ZNK5realm11DummyParent14get_short_pathEv", noexcept fn(_this: &DummyParent) -> Path {
    Path::EMPTY
});
export!("_ZNK5realm11DummyParent15get_stable_pathEv", noexcept fn(_this: &DummyParent) -> LocalVec<u64> {
    LocalVec::new()
});
export!("_ZNK5realm11DummyParent14parent_versionEv", noexcept fn(_this: &DummyParent) -> u32 { 0 });
export!("_ZNK5realm11DummyParent16update_if_neededEv", noexcept fn(_this: &DummyParent) -> UpdateStatus {
    UpdateStatus::Updated
});
export!("_ZNK5realm11DummyParent18get_collection_refENS_11StableIndexENS_14CollectionTypeE",
    noexcept fn(this: &DummyParent, _index: u64, _type: u32) -> usize {
        this.r#ref
    }
);
export!("_ZNK5realm11DummyParent22update_content_versionEv", noexcept fn(_this: &DummyParent) {});
export!("_ZNK5realm11DummyParent8get_pathEv", noexcept fn(_this: &DummyParent) -> FullPath {
    FullPath::EMPTY
});
export!("_ZNK5realm11DummyParent9add_indexERSt6vectorINS_11PathElementESaIS2_EERKNS_11StableIndexE",
    noexcept fn(_this: &DummyParent, _path: *mut Path, _index: *const u64) {}
);
export!("_ZNK5realm11DummyParent9get_tableEv", noexcept fn(this: &DummyParent) -> TableRef {
    this.obj.table
});
export!("_ZNK5realm16CollectionParent20check_collection_refENS_11StableIndexENS_14CollectionTypeE",
    noexcept fn(_this: *const u8, _index: u64, _type: u32) -> bool {
        true
    }
);

// ---------------------------------------------------------------------------
// _Sp_counted_ptr_inplace<Dictionary, std::allocator<void>>

/// The block of `std::make_shared<Dictionary>`. The dictionary is not typed yet.
type DictionaryBlock = InPlaceBlock<[u64; L::Dictionary_SIZE / 8]>;

export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv",
    unsafe noexcept fn(this: *mut DictionaryBlock) {
        // SAFETY: the last reference to the dictionary is gone.
        unsafe { crate::dictionary::d1(InPlaceBlock::object(this).cast()) }
    }
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv",
    unsafe noexcept fn(this: *mut DictionaryBlock) {
        // SAFETY: the last reference to the block is gone.
        unsafe { InPlaceBlock::free(this) }
    }
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev",
    unsafe noexcept fn(this: *mut DictionaryBlock) {
        // SAFETY: C++ deletes the block once.
        unsafe { InPlaceBlock::free(this) }
    }
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info",
    unsafe noexcept fn(this: *mut DictionaryBlock, type_info: *const u8) -> *mut u8 {
        // SAFETY: C++ passes a block and a `type_info`.
        unsafe { InPlaceBlock::get_deleter(this, type_info).cast() }
    }
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev",
    noexcept fn(_this: *mut u8) {}
);
export!("_ZNSt23_Sp_counted_ptr_inplaceIN5realm10DictionaryESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev",
    noexcept fn(_this: *mut u8) {}
);

// ---------------------------------------------------------------------------
// BPlusTreeMixed

extern "C" {
    /// The destructor of the base class.
    #[link_name = "_ZN5realm9BPlusTreeINS_5MixedEED1Ev"]
    fn bptree_mixed_base_d1(this: *mut u8);
}

export!("_ZN5realm14BPlusTreeMixedD1Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ destroys the tree once.
    unsafe { bptree_mixed_base_d1(this) }
});
export!("_ZN5realm14BPlusTreeMixedD2Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ destroys the tree once.
    unsafe { bptree_mixed_base_d1(this) }
});
export!("_ZN5realm14BPlusTreeMixedD0Ev", unsafe noexcept fn(this: *mut u8) {
    // SAFETY: C++ destroys the tree once, and has allocated it.
    unsafe {
        bptree_mixed_base_d1(this);
        operator_delete(this, L::BPlusTreeMixed_SIZE)
    }
});

// ---------------------------------------------------------------------------
// libstdc++

/// `std::vector<size_t>::_M_erase(first, last)`
#[export_name = "_ZNSt6vectorImSaImEE8_M_eraseEN9__gnu_cxx17__normal_iteratorIPmS1_EES5_"]
extern "C" fn vec_usize_erase(vec: &mut StdVec<usize>, first: *mut usize, last: *mut usize) -> *mut usize {
    let index = |at: *mut usize| (at.addr() - vec.begin().addr()) / size_of::<usize>();
    let (from, to) = (index(first), index(last));
    let len = vec.len();
    vec.as_mut_slice().copy_within(to.., from);
    vec.truncate(len - (to - from));
    first
}

/// `~vector()` of elements without a destructor.
macro_rules! vector_d1 {
    ($T:ty, $($sym:literal)*) => {$(
        export!($sym, unsafe noexcept fn(this: *mut LocalVec<$T>) {
            // SAFETY: C++ destroys the vector once.
            unsafe { this.drop_in_place() }
        });
    )*};
}
vector_d1!(CascadeLink,
    "_ZNSt6vectorIN5realm12CascadeState4LinkESaIS2_EED1Ev" "_ZNSt6vectorIN5realm12CascadeState4LinkESaIS2_EED2Ev"
);
// A pair of a table key and an object key, which has the size of a link.
vector_d1!(ObjLink,
    "_ZNSt6vectorISt4pairIN5realm8TableKeyENS1_6ObjKeyEESaIS4_EED1Ev"
    "_ZNSt6vectorISt4pairIN5realm8TableKeyENS1_6ObjKeyEESaIS4_EED2Ev"
);

export!("_ZNSt16_Sp_counted_baseILN9__gnu_cxx12_Lock_policyE2EE15_M_weak_releaseEv", unsafe noexcept fn(control: *mut u8) {
    // SAFETY: C++ passes a block that it has a weak reference to.
    unsafe { crate::db::sp_weak_release(control) }
});
