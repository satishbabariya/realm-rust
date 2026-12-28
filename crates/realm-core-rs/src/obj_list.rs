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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ops::Deref;
use core::ptr::NonNull;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::abi::vtable::Slot;
use crate::cxx::operator_delete;
use crate::obj::Obj;
use crate::types::TableRef;

/// The `ObjList` base of an object. A reference to one is a promise that the object is constructed.
#[repr(C)]
pub(crate) struct ObjList {
    vtable: *const u8,
}

impl ObjList {
    /// # Safety
    /// `this` must be null, or a constructed `ObjList` that exists during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> Option<&'a ObjList> {
        // SAFETY: same contract.
        unsafe { this.cast::<ObjList>().as_ref() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// The virtual function at this offset.
    ///
    /// # Safety
    /// The slot must have a function of the type `F`.
    unsafe fn method<F: Copy>(&self, slot: usize) -> F {
        // SAFETY: same contract. The object has a vtable.
        unsafe { vtable_fn::<F>(self.as_ptr(), slot) }
    }

    /// `size()`
    pub(crate) fn len(&self) -> usize {
        type Size = unsafe extern "C-unwind" fn(*const u8) -> usize;
        // SAFETY: the slot has this signature.
        unsafe { self.method::<Size>(L::ObjList_size_VSLOT)(self.as_ptr()) } // Throws
    }

    /// `get_key(ndx)`. Throws if there is no such object.
    pub(crate) fn key(&self, ndx: usize) -> i64 {
        type GetKey = unsafe extern "C-unwind" fn(*const u8, usize) -> i64;
        // SAFETY: the slot has this signature.
        unsafe { self.method::<GetKey>(L::ObjList_get_key_VSLOT)(self.as_ptr(), ndx) } // Throws
    }

    /// `get_target_table()`
    pub(crate) fn target_table(&self) -> TableRef {
        type GetTargetTable = unsafe extern "C-unwind" fn(*const u8) -> TableRef;
        const SLOT: usize = 0x18;
        // SAFETY: the slot has this signature.
        unsafe { self.method::<GetTargetTable>(SLOT)(self.as_ptr()) } // Throws
    }

    /// `sync_if_needed()`
    pub(crate) fn sync_if_needed(&self) {
        type SyncIfNeeded = unsafe extern "C-unwind" fn(*const u8);
        // SAFETY: the slot has this signature.
        unsafe { self.method::<SyncIfNeeded>(L::ObjList_sync_if_needed_VSLOT)(self.as_ptr()) } // Throws
    }

    /// `get_owning_obj()`
    pub(crate) fn owning_obj(&self) -> Obj {
        type GetOwningObj = unsafe extern "C-unwind" fn(*const u8) -> Obj;
        // SAFETY: the slot has this signature.
        unsafe { self.method::<GetOwningObj>(L::ObjList_get_owning_obj_VSLOT)(self.as_ptr()) } // Throws
    }

    /// `get_owning_col_key()`
    pub(crate) fn owning_col_key(&self) -> i64 {
        type GetOwningColKey = unsafe extern "C-unwind" fn(*const u8) -> i64;
        // SAFETY: the slot has this signature.
        unsafe { self.method::<GetOwningColKey>(L::ObjList_get_owning_col_key_VSLOT)(self.as_ptr()) } // Throws
    }
}

/// A `std::unique_ptr<ObjList>` that is not null. `Option` of it has the null.
#[repr(transparent)]
pub(crate) struct ObjListBox(NonNull<ObjList>);
const _: () = assert!(size_of::<Option<ObjListBox>>() == size_of::<*mut u8>());

impl ObjListBox {
    /// # Safety
    /// `list` must be null, or the `ObjList` base of an object from `operator new` that this owns now.
    pub(crate) unsafe fn from_raw(list: *mut u8) -> Option<Self> {
        NonNull::new(list.cast()).map(ObjListBox)
    }

    pub(crate) fn into_raw(self) -> *mut u8 {
        core::mem::ManuallyDrop::new(self).0.as_ptr().cast()
    }
}

impl Deref for ObjListBox {
    type Target = ObjList;

    fn deref(&self) -> &ObjList {
        // SAFETY: this owns the object.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for ObjListBox {
    fn drop(&mut self) {
        /// The deleting destructor.
        const DELETE_VSLOT: usize = 8;
        type Delete = unsafe extern "C-unwind" fn(*mut u8);
        // SAFETY: this owns the object. The slot has this signature.
        unsafe { self.method::<Delete>(DELETE_VSLOT)(self.as_ptr()) }
    }
}

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "__cxa_pure_virtual"]
    fn cxa_pure_virtual();
}

/// `ObjList::~ObjList()` D1/D2: nothing to destroy.
#[export_name = "_ZN5realm7ObjListD1Ev"]
pub extern "C" fn obj_list_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm7ObjListD2Ev"]
pub extern "C" fn obj_list_d2(_this: *mut u8) {}
/// `ObjList::~ObjList()` D0: `operator delete(this, sizeof(ObjList))`.
///
/// # Safety
/// `this` must be an `ObjList` from `operator new` that is not used again.
#[export_name = "_ZN5realm7ObjListD0Ev"]
pub unsafe extern "C" fn obj_list_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, 8) };
}

/// `virtual bool ObjList::matches(const ObjList&) const { return true; }`
#[export_name = "_ZNK5realm7ObjList7matchesERKS0_"]
pub extern "C" fn obj_list_matches(_this: *const u8, _other: *const u8) -> bool {
    true
}

/// `virtual Obj ObjList::get_owning_obj() const { return {}; }` (sret).
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZNK5realm7ObjList14get_owning_objEv"]
pub unsafe extern "C" fn obj_list_get_owning_obj(ret: *mut Obj, _this: *const u8) -> *mut Obj {
    // SAFETY: same contract.
    unsafe { ret.write(Obj::null()) };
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
