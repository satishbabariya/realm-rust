//! The inline virtuals of `CollectionBaseImpl<SetBase>` (collection.hpp), which every set's vtable
//! has, and the members of `Set<ObjKey>` (set.hpp), the set inside a `LnkSet`.
//! thread_safe_reference.cpp.o was the last C++ object to define them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};

use super::SetBase;
use crate::abi::array::vtable_fn;
use crate::bpt::export;
use crate::collection::base::{CollectionBaseImpl, CollectionType, UpdateStatus};
use crate::collection_parent::set_t::{set_fn, sp_fn, OptBoolArg, Pair, Set, SetElem, SpVt, ARRAY_PARENT};
use crate::collection_parent::{OptM, SpDeleter, M};
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::KeyE;
use crate::obj::Obj;
use crate::path_element::{FullPath, Path};
use crate::shared_ptr::SharedPtr;

/// The part of a `Set<T>` that `CollectionBaseImpl<SetBase>` sees, which is the same for every `T`.
#[repr(C)]
struct SetHead {
    set: SetBase,
    base: CollectionBaseImpl,
}
const _: () = {
    assert!(offset_of!(SetHead, base) == ARRAY_PARENT);
    assert!(offset_of!(Set<KeyE>, base) == ARRAY_PARENT && ARRAY_PARENT == 0x10);
};

impl SetHead {
    /// The virtual `update_if_needed()`
    fn virtual_update_if_needed(&self) -> UpdateStatus {
        /// Where the vtable of a set has it.
        const UPDATE_IF_NEEDED: usize = 0x140;
        type Update = unsafe extern "C-unwind" fn(*const u8) -> UpdateStatus;
        let this = self.set.as_ptr();
        // SAFETY: the slot has this signature.
        unsafe { vtable_fn::<Update>(this, UPDATE_IF_NEEDED)(this) } // Throws
    }

    /// `has_changed()`. This does not throw.
    fn has_changed(&self) -> bool {
        self.base.has_changed(|| {
            self.virtual_update_if_needed(); // Throws
        })
    }
}

impl<E: SetElem> Set<E> {
    /// `has_changed()`. This does not throw.
    pub(crate) fn has_changed(&self) -> bool {
        // SAFETY: every set starts with this head.
        unsafe { &*core::ptr::from_ref(self).cast::<SetHead>() }.has_changed()
    }
}

export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE11is_attachedEv", noexcept fn(this: &SetHead) -> bool {
    this.base.is_attached(CollectionType::Set)
});
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE11has_changedEv", noexcept fn(this: &SetHead) -> bool {
    this.has_changed()
});
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE11get_col_keyEv", noexcept fn(this: &SetHead) -> i64 {
    this.base.col_key()
});
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE19get_collection_typeEv",
    noexcept fn(_this: *const u8) -> CollectionType {
        CollectionType::Set
    }
);
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE7get_objEv", noexcept fn(this: &SetHead) -> *const Obj {
    this.base.obj()
});
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE13get_child_refEm",
    noexcept fn(this: &SetHead, _ndx: usize) -> usize {
        this.base.collection_ref(CollectionType::Set)
    }
);
export!("_ZThn16_NK5realm18CollectionBaseImplINS_7SetBaseEE13get_child_refEm",
    noexcept fn(this: &CollectionBaseImpl, _ndx: usize) -> usize {
        this.collection_ref(CollectionType::Set)
    }
);
export!("_ZN5realm18CollectionBaseImplINS_7SetBaseEE16update_child_refEmm",
    fn(this: &SetHead, _ndx: usize, r#ref: usize) {
        this.base.set_collection_ref(r#ref, CollectionType::Set) // Throws
    }
);
export!("_ZThn16_N5realm18CollectionBaseImplINS_7SetBaseEE16update_child_refEmm",
    fn(this: &CollectionBaseImpl, _ndx: usize, r#ref: usize) {
        this.set_collection_ref(r#ref, CollectionType::Set) // Throws
    }
);
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE8get_pathEv", fn(this: &SetHead) -> FullPath {
    this.base.path() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE14get_short_pathEv", fn(this: &SetHead) -> Path {
    this.base.short_path() // Throws
});
export!("_ZNK5realm18CollectionBaseImplINS_7SetBaseEE15get_stable_pathEv", fn(this: &SetHead) -> LocalVec<u64> {
    this.base.stable_path() // Throws
});
export!("_ZN5realm18CollectionBaseImplINS_7SetBaseEE9set_ownerERKNS_3ObjENS_6ColKeyE",
    unsafe fn(this: *mut SetHead, owner: &Obj, col: i64) {
        // SAFETY: C++ passes a set.
        unsafe { CollectionBaseImpl::set_owner(&raw mut (*this).base, owner, col) } // Throws
    }
);
export!("_ZN5realm18CollectionBaseImplINS_7SetBaseEE9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE",
    unsafe fn(this: *mut SetHead, parent: &mut SharedPtr, index: u64) {
        // SAFETY: C++ passes a set, and a parent that is not null.
        unsafe {
            let parent = core::mem::replace(parent, SharedPtr::null());
            CollectionBaseImpl::set_owner_parent(&raw mut (*this).base, parent, index) // Throws
        }
    }
);

// --- Set<ObjKey> ---------------------------------------------------------------------------------

impl SpVt for KeyE {
    fn sp_vt() -> *const u8 {
        extern "C" {
            #[link_name = "_ZTVSt19_Sp_counted_deleterIPN5realm3SetINS0_6ObjKeyEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
            static VTABLE: [*const u8; 0];
        }
        (&raw const VTABLE).cast()
    }
}

mod key_set {
    use super::*;

    set_fn!(KeyE, avg, "_ZNK5realm3SetINS_6ObjKeyEE3avgEPm");
    set_fn!(KeyE, clear, "_ZN5realm3SetINS_6ObjKeyEE5clearEv");
    set_fn!(KeyE, clone, "_ZNK5realm3SetINS_6ObjKeyEE5cloneEv");
    set_fn!(KeyE, clone_collection, "_ZNK5realm3SetINS_6ObjKeyEE16clone_collectionEv");
    set_fn!(KeyE, d0, "_ZN5realm3SetINS_6ObjKeyEED0Ev");
    set_fn!(KeyE, d1, "_ZN5realm3SetINS_6ObjKeyEED1Ev");
    set_fn!(KeyE, distinct, "_ZNK5realm3SetINS_6ObjKeyEE8distinctERSt6vectorImSaImEESt8optionalIbE");
    set_fn!(KeyE, erase_any, "_ZN5realm3SetINS_6ObjKeyEE9erase_anyENS_5MixedE");
    set_fn!(KeyE, erase_null, "_ZN5realm3SetINS_6ObjKeyEE10erase_nullEv");
    set_fn!(KeyE, find_any, "_ZNK5realm3SetINS_6ObjKeyEE8find_anyENS_5MixedE");
    set_fn!(KeyE, get_any, "_ZNK5realm3SetINS_6ObjKeyEE7get_anyEm");
    set_fn!(KeyE, insert_any, "_ZN5realm3SetINS_6ObjKeyEE10insert_anyENS_5MixedE");
    set_fn!(KeyE, insert_null, "_ZN5realm3SetINS_6ObjKeyEE11insert_nullEv");
    set_fn!(KeyE, is_null, "_ZNK5realm3SetINS_6ObjKeyEE7is_nullEm");
    set_fn!(KeyE, max, "_ZNK5realm3SetINS_6ObjKeyEE3maxEPm");
    set_fn!(KeyE, min, "_ZNK5realm3SetINS_6ObjKeyEE3minEPm");
    set_fn!(KeyE, size, "_ZNK5realm3SetINS_6ObjKeyEE4sizeEv");
    set_fn!(KeyE, sort, "_ZNK5realm3SetINS_6ObjKeyEE4sortERSt6vectorImSaImEEb");
    set_fn!(KeyE, sum, "_ZNK5realm3SetINS_6ObjKeyEE3sumEPm");
    set_fn!(KeyE, thunk_d0, "_ZThn16_N5realm3SetINS_6ObjKeyEED0Ev");
    set_fn!(KeyE, thunk_d1, "_ZThn16_N5realm3SetINS_6ObjKeyEED1Ev");
    set_fn!(KeyE, update_if_needed, "_ZNK5realm3SetINS_6ObjKeyEE16update_if_neededEv");
    sp_fn!(KeyE, d0, "_ZNSt19_Sp_counted_deleterIPN5realm3SetINS0_6ObjKeyEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev", "_ZTSSt14default_deleteIN5realm3SetINS0_6ObjKeyEEEE");
    sp_fn!(KeyE, d1, "_ZNSt19_Sp_counted_deleterIPN5realm3SetINS0_6ObjKeyEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev", "_ZTSSt14default_deleteIN5realm3SetINS0_6ObjKeyEEEE");
    sp_fn!(KeyE, d1, "_ZNSt19_Sp_counted_deleterIPN5realm3SetINS0_6ObjKeyEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev", "_ZTSSt14default_deleteIN5realm3SetINS0_6ObjKeyEEEE");
    sp_fn!(KeyE, destroy, "_ZNSt19_Sp_counted_deleterIPN5realm3SetINS0_6ObjKeyEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv", "_ZTSSt14default_deleteIN5realm3SetINS0_6ObjKeyEEEE");
    sp_fn!(KeyE, dispose, "_ZNSt19_Sp_counted_deleterIPN5realm3SetINS0_6ObjKeyEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv", "_ZTSSt14default_deleteIN5realm3SetINS0_6ObjKeyEEEE");
    sp_fn!(KeyE, get_deleter, "_ZNSt19_Sp_counted_deleterIPN5realm3SetINS0_6ObjKeyEEESt14default_deleteIS3_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info", "_ZTSSt14default_deleteIN5realm3SetINS0_6ObjKeyEEEE");
}
