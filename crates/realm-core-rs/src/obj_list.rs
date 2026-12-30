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

use core::marker::PhantomData;
use core::ops::Deref;
use core::ptr::NonNull;

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, Slot};
use crate::libstdcxx::StdVec;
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

/// A class whose objects are used as an [`ObjList`] too: a collection of links.
///
/// # Safety
/// `OBJ_LIST` must be the offset of an [`ObjListPart`] for this class.
pub(crate) unsafe trait ObjListClass: Sized + 'static {
    const OBJ_LIST: usize;

    fn len(&self) -> usize;
    fn target_table(&self) -> TableRef;
    fn key(&self, ndx: usize) -> i64;
    fn object(&self, ndx: usize) -> Obj;
    fn sync_if_needed(&self);
    /// Adds the keys and the content versions of the tables that this depends on.
    fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>);
    fn clone_list(&self) -> Self;
    fn owning_obj(&self) -> Obj;
    fn owning_col_key(&self) -> i64;

    /// This as an `ObjList`.
    fn obj_list(&self) -> *mut u8 {
        (&raw const *self).cast::<u8>().wrapping_add(Self::OBJ_LIST).cast_mut()
    }

    /// This as an `ObjList` that the caller owns.
    fn into_obj_list(self) -> *mut u8 {
        Box::into_raw(Box::new(self)).cast::<u8>().wrapping_add(Self::OBJ_LIST)
    }
}

/// The [`ObjList`] in an object of an [`ObjListClass`].
#[repr(transparent)]
pub(crate) struct ObjListPart<T>(ObjList, PhantomData<fn() -> T>);

impl<T: ObjListClass> ObjListPart<T> {
    const VTABLE: &'static [Slot; 15] = &[
        Slot::new(core::ptr::null()),
        Slot::new(TI_OBJ_LIST.as_ptr().cast()),
        // Nothing calls the destructor that does not delete.
        Slot::new(core::ptr::null()),
        Slot::new(Self::delete as *const u8),
        Slot::new(Self::len as *const u8),
        Slot::new(Self::target_table as *const u8),
        Slot::new(Self::key as *const u8),
        Slot::new(Self::object as *const u8),
        Slot::new(Self::sync_if_needed as *const u8),
        Slot::new(Self::add_dependencies as *const u8),
        Slot::new(Self::is_in_sync as *const u8),
        Slot::new(Self::clone_list as *const u8),
        Slot::new(Self::matches as *const u8),
        Slot::new(Self::owning_obj as *const u8),
        Slot::new(Self::owning_col_key as *const u8),
    ];

    pub(crate) const fn new() -> Self {
        ObjListPart(ObjList { vtable: address_point(Self::VTABLE) }, PhantomData)
    }

    fn object_of(&self) -> *mut T {
        self.0.as_ptr().wrapping_sub(T::OBJ_LIST).cast()
    }

    fn class(&self) -> &T {
        // SAFETY: this is a part of such an object.
        unsafe { &*self.object_of() }
    }

    /// # Safety
    /// The object must be from [`ObjListClass::into_obj_list`]. It is not used again.
    unsafe extern "C-unwind" fn delete(&self) {
        // SAFETY: same contract.
        drop(unsafe { Box::from_raw(self.object_of()) });
    }

    extern "C-unwind" fn len(&self) -> usize {
        self.class().len() // Throws
    }

    extern "C-unwind" fn target_table(&self) -> TableRef {
        self.class().target_table() // Throws
    }

    extern "C-unwind" fn key(&self, ndx: usize) -> i64 {
        self.class().key(ndx) // Throws
    }

    extern "C-unwind" fn object(&self, ndx: usize) -> Obj {
        self.class().object(ndx) // Throws
    }

    extern "C-unwind" fn sync_if_needed(&self) {
        self.class().sync_if_needed() // Throws
    }

    extern "C-unwind" fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>) {
        self.class().add_dependencies(versions) // Throws
    }

    extern "C-unwind" fn is_in_sync(&self) -> bool {
        true
    }

    /// # Safety
    /// `copy` must be writable.
    unsafe extern "C-unwind" fn clone_list(copy: *mut *mut u8, this: &Self) -> *mut *mut u8 {
        // SAFETY: same contract.
        unsafe { copy.write(this.class().clone_list().into_obj_list()) }; // Throws
        copy
    }

    /// `matches(other)`: whether the owner and the column are the same.
    extern "C-unwind" fn matches(&self, other: &ObjList) -> bool {
        self.class().owning_obj().key == other.owning_obj().key && self.class().owning_col_key() == other.owning_col_key()
    }

    extern "C-unwind" fn owning_obj(&self) -> Obj {
        self.class().owning_obj()
    }

    extern "C-unwind" fn owning_col_key(&self) -> i64 {
        self.class().owning_col_key()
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
}

#[export_name = "_ZN5realm7ObjListD2Ev"]
pub extern "C" fn obj_list_d2(_this: *mut u8) {}

/// `virtual bool ObjList::matches(const ObjList&) const { return true; }`
pub extern "C" fn obj_list_matches(_this: *const u8, _other: *const u8) -> bool {
    true
}

/// `virtual Obj ObjList::get_owning_obj() const { return {}; }` (sret).
///
/// # Safety
/// `ret` must be writable.
pub unsafe extern "C" fn obj_list_get_owning_obj(ret: *mut Obj, _this: *const u8) -> *mut Obj {
    // SAFETY: same contract.
    unsafe { ret.write(Obj::null()) };
    ret
}

/// `virtual ColKey ObjList::get_owning_col_key() const { return {}; }`: the
/// null ColKey.
pub extern "C" fn obj_list_get_owning_col_key(_this: *const u8) -> i64 {
    0x7fff_ffff_ffff_ffff
}

pub static TS_OBJ_LIST: [u8; 17] = *b"N5realm7ObjListE\0";

#[export_name = "_ZTIN5realm7ObjListE"]
pub static TI_OBJ_LIST: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_OBJ_LIST.as_ptr()),
];
