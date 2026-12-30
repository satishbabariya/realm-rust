//! `CollectionBaseImpl<Interface>`: the state that lists, sets and dictionaries share. It says
//! which column or element of which object the collection is, and when the accessor was last
//! brought up to date.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod header_inline;

use core::cell::{Cell, UnsafeCell};
use core::mem::{offset_of, ManuallyDrop, MaybeUninit};
use core::ops::Deref;
use core::ptr::{addr_of_mut, null_mut, NonNull};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::bpt::{construct_tree, Bpt};
use crate::collection_parent::collection_parent_d2;
use crate::collection_parent::set_t::OptBoolArg;
use crate::cxx::{operator_delete, operator_new, try_catch_all};
use crate::db::{p_bytes, sp_add_ref_lock};
use crate::dictionary::Dictionary;
use crate::error_codes::code;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::lst::ListBase;
use crate::obj::{build_index, get_alloc as obj_get_alloc, get_target_table, CascadeState, Obj};
use crate::path_element::{FullPath, Path, PathElement};
use crate::replication::handle::Replication;
use crate::set::SetBase;
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::throw::{throw, throw_format, Class};
use crate::transact_log::StableIndex;
use crate::types::{Mixed, ObjLink, StringData, TableRef};

/// The attribute bit of a `ColKey` for a nullable column.
const COL_NULLABLE: i64 = 1 << 26;

/// `UpdateStatus`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UpdateStatus {
    Detached = L::UpdateStatus_Detached,
    Updated = L::UpdateStatus_Updated,
    NoChange = 2,
}

/// `CollectionType`
#[repr(u32)]
#[derive(Clone, Copy)]
pub(crate) enum CollectionType {
    List = L::CollectionType_List,
    Set = L::CollectionType_Set,
    Dictionary = L::CollectionType_Dictionary,
}

impl CollectionType {
    /// The type of a `Mixed` that is such a collection.
    pub(crate) const fn data_type(self) -> i32 {
        self as i32
    }

    /// `Mixed(ref, type)`
    pub(crate) const fn mixed(self, r#ref: usize) -> Mixed {
        Mixed::new(self.data_type(), [r#ref as u64, 0])
    }

    /// `throw IllegalOperation(util::format("Not a %1", type))`
    #[cold]
    pub(crate) fn throw_not_this(self) -> ! {
        throw_format(Class::IllegalOperation, code::IllegalOperation, c"Not a %1", &[p_bytes(self.name())])
    }

    /// What `operator<<` writes.
    pub(crate) const fn name(self) -> &'static [u8] {
        match self {
            Self::List => b"list",
            Self::Set => b"set",
            Self::Dictionary => b"dictionary",
        }
    }
}

/// A C++ `CollectionBase`: any list, set or dictionary, used through its virtual members. A
/// reference to one is a promise that it is constructed, and that its owner is alive if it has one.
#[repr(C)]
pub(crate) struct CollectionBase {
    vptr: Cell<*const u8>,
}

/// Calls the virtual function in a slot, which has these parameters after `this`.
macro_rules! call_virtual {
    ($this:expr, $slot:ident $(, $arg:expr => $type:ty)* $(; $ret:ty)?) => {{
        let this = $this.as_ptr();
        vtable_fn::<unsafe extern "C-unwind" fn(*mut u8 $(, $type)*) $(-> $ret)?>(this, L::$slot)(this $(, $arg)*)
    }};
}

impl CollectionBase {
    pub(crate) fn new(vptr: *const u8) -> Self {
        CollectionBase { vptr: Cell::new(vptr) }
    }

    /// # Safety
    /// `this` must point to a collection as described above, during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*this.cast() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    /// `size()`
    pub(crate) fn len(&self) -> usize {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_size_VSLOT; usize) } // Throws
    }

    /// `get_any(ndx)`
    pub(crate) fn get_any(&self, ndx: usize) -> Mixed {
        // SAFETY: the slot has this signature. A `Mixed` is returned in memory.
        unsafe { call_virtual!(self, CollectionBase_get_any_VSLOT, ndx => usize; Mixed) } // Throws
    }

    /// `sort(indices, ascending)`: replaces `indices` by the indices of the elements in sorted order.
    pub(crate) fn sort(&self, indices: &mut LocalVec<usize>, ascending: bool) {
        // SAFETY: the slot has this signature.
        unsafe {
            call_virtual!(self, SetBase_sort_VSLOT, &mut indices.0 => &mut StdVec<usize>, ascending => bool) // Throws
        }
    }

    /// `distinct(indices, order)`: replaces `indices` by those of the first of each group of equal elements, which are
    /// sorted if there is an order (true is ascending).
    pub(crate) fn distinct(&self, indices: &mut LocalVec<usize>, order: Option<bool>) {
        let order = OptBoolArg { v: order.unwrap_or_default().into(), e: order.is_some() };
        // SAFETY: the slot has this signature.
        unsafe {
            call_virtual!(self, CollectionBase_distinct_VSLOT, &mut indices.0 => &mut StdVec<usize>, order => OptBoolArg) // Throws
        }
    }

    /// `has_changed()`: whether it was changed since the last call.
    pub(crate) fn has_changed(&self) -> bool {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_has_changed_VSLOT; bool) } // Throws
    }

    /// The index of the element with this number in its `StableIndex`, if it still exists. Only lists of mixed values
    /// and dictionaries have such numbers.
    pub(crate) fn find_salt(&self, salt: i64) -> Option<usize> {
        let index = StableIndex::element(salt).to_bits();
        let ndx = match (self.as_list_of_mixed(), self.as_dictionary()) {
            (Some(list), _) => list.find_index(index),             // Throws
            (_, Some(dictionary)) => dictionary.find_index(index), // Throws
            _ => return None,
        };
        (ndx != usize::MAX).then_some(ndx)
    }

    /// `is_attached()`: whether the object still exists.
    pub(crate) fn is_attached(&self) -> bool {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_is_attached_VSLOT; bool) } // Throws
    }

    /// `insert_collection(element, type)`
    pub(crate) fn insert_collection(&self, element: &PathElement, collection_type: CollectionType) {
        // SAFETY: the slot has this signature.
        unsafe {
            call_virtual!(self, CollectionBase_insert_collection_VSLOT, element => *const PathElement, collection_type => CollectionType) // Throws
        }
    }

    /// `set_collection(element, type)`
    pub(crate) fn set_collection(&self, element: &PathElement, collection_type: CollectionType) {
        // SAFETY: the slot has this signature.
        unsafe {
            call_virtual!(self, CollectionBase_set_collection_VSLOT, element => *const PathElement, collection_type => CollectionType) // Throws
        }
    }

    /// `find_any(value)`: the index of the first element that is equal, or `usize::MAX`.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    pub(crate) unsafe fn find_any(&self, value: Mixed) -> usize {
        // SAFETY: same contract. The slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_find_any_VSLOT, value => Mixed; usize) } // Throws
    }

    /// `clear()`
    pub(crate) fn clear(&self) {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_clear_VSLOT) } // Throws
    }

    /// `&get_obj()`: the object of the owner. It has no table if there is no owner.
    pub(crate) fn obj_ptr(&self) -> *const Obj {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_get_obj_VSLOT; *const Obj) }
    }

    /// `get_obj()`: a copy of the object.
    pub(crate) fn obj(&self) -> Obj {
        // SAFETY: the object is constructed, and a plain value.
        unsafe { (*self.obj_ptr()).clone() }
    }

    /// `get_owner_key()`: the key of the object.
    pub(crate) fn owner_key(&self) -> i64 {
        // SAFETY: the object is constructed.
        unsafe { (*self.obj_ptr()).key }
    }

    /// `get_table()`: the table of the object. Throws if the ref to it is null or stale.
    pub(crate) fn table(&self) -> &Table {
        // SAFETY: the collection has the object, or its owner has it.
        unsafe { (*self.obj_ptr()).table() } // Throws
    }

    /// The table of the object, even if it is detached.
    pub(crate) fn unchecked_table(&self) -> &Table {
        // SAFETY: as in `table`.
        unsafe { (*self.obj_ptr()).unchecked_table() }
    }

    /// `get_stable_path()`: as [`short_path`](Self::short_path), with indices that do not change.
    pub(crate) fn stable_path(&self) -> LocalVec<StableIndex> {
        // SAFETY: the slot has this signature. A vector is returned in memory.
        unsafe { call_virtual!(self, CollectionBase_get_stable_path_VSLOT; LocalVec<StableIndex>) } // Throws
    }

    /// `translate_index(ndx)`: the index that is stored for this one.
    pub(crate) fn translate_index(&self, ndx: usize) -> usize {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_translate_index_VSLOT, ndx => usize; usize) } // Throws
    }

    /// `get_col_key()`
    pub(crate) fn col_key(&self) -> i64 {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_get_col_key_VSLOT; i64) }
    }

    /// `get_short_path()`: where the collection is in its object.
    pub(crate) fn short_path(&self) -> Path {
        // SAFETY: the slot has this signature. A vector is returned in memory.
        unsafe { call_virtual!(self, CollectionBase_get_short_path_VSLOT; Path) } // Throws
    }

    /// `get_collection_type()`
    pub(crate) fn collection_type(&self) -> CollectionType {
        // SAFETY: the slot has this signature.
        unsafe { call_virtual!(self, CollectionBase_get_collection_type_VSLOT; CollectionType) }
    }

    /// `get_property_name()`: the name of the column, which stays there.
    pub(crate) fn property_name(&self) -> StringData {
        // `get_table()->get_column_name(get_col_key())`
        let table = self.obj().table_ref();
        // SAFETY: the table of the owner is alive as long as the collection is used.
        unsafe { Table::from_ref(&table) }.column_name(self.col_key()) // Throws
    }

    /// `operator==`: whether both are of the same column of the same object.
    pub(crate) fn is_same_as(&self, other: &Self) -> bool {
        let (this_obj, other_obj) = (self.obj(), other.obj());
        this_obj.table == other_obj.table && this_obj.key == other_obj.key && self.col_key() == other.col_key()
    }

    /// `get_list(element)`: a `Lst<Mixed>` for the list that this element is.
    pub(crate) fn list_at(&self, element: &PathElement) -> SharedPtr {
        // SAFETY: the slot is that of a function that makes a nested collection.
        unsafe { self.nested_at(L::CollectionBase_get_list_VSLOT, element) } // Throws
    }

    /// `get_dictionary(element)`: a `Dictionary` for the one that this element is.
    pub(crate) fn dictionary_at(&self, element: &PathElement) -> SharedPtr {
        // SAFETY: as in `list_at`.
        unsafe { self.nested_at(L::CollectionBase_get_dictionary_VSLOT, element) } // Throws
    }

    /// # Safety
    /// `slot` must be that of `get_list` or `get_dictionary`.
    unsafe fn nested_at(&self, slot: usize, element: &PathElement) -> SharedPtr {
        // C++ returns a `shared_ptr` through a pointer. A Rust struct of this size would be in registers.
        type Get = unsafe extern "C-unwind" fn(*mut SharedPtr, *const u8, *const PathElement) -> *mut SharedPtr;
        let mut nested = MaybeUninit::uninit();
        // SAFETY: both slots have this signature, and the function writes the result.
        unsafe {
            vtable_fn::<Get>(self.as_ptr(), slot)(nested.as_mut_ptr(), self.as_ptr(), element); // Throws
            nested.assume_init()
        }
    }

    /// `set_owner(owner, col_key)`
    pub(crate) fn set_owner(&self, owner: &Obj, col_key: i64) {
        // SAFETY: the slot has this signature.
        unsafe {
            call_virtual!(self, CollectionBase_set_owner_obj_VSLOT, owner => *const Obj, col_key => i64) // Throws
        }
    }

    /// `dynamic_cast<const Lst<Mixed>*>(this)`
    pub(crate) fn as_list_of_mixed(&self) -> Option<&LstMixed> {
        // SAFETY: the type info is that of the class.
        unsafe { self.dynamic_cast(&raw const TI_LST_MIXED) }
    }

    /// `dynamic_cast<const LstBase*>(this)`
    pub(crate) fn as_list(&self) -> Option<&ListBase> {
        // SAFETY: the type info is that of the base of all lists.
        unsafe { self.dynamic_cast(&raw const TI_LST_BASE) }
    }

    /// `dynamic_cast<const LnkLst*>(this)`
    pub(crate) fn as_link_list(&self) -> Option<&LnkLst> {
        // SAFETY: the type info is that of the class.
        unsafe { self.dynamic_cast(&raw const TI_LNK_LST) }
    }

    /// `dynamic_cast<const SetBase*>(this)`
    pub(crate) fn as_set(&self) -> Option<&SetBase> {
        // SAFETY: the type info is that of the class.
        unsafe { self.dynamic_cast(&raw const TI_SET_BASE) }
    }

    /// `dynamic_cast<const Dictionary*>(this)`
    pub(crate) fn as_dictionary(&self) -> Option<&Dictionary> {
        // SAFETY: the type info is that of the class.
        unsafe { self.dynamic_cast(&raw const TI_DICTIONARY) }
    }

    /// # Safety
    /// `target` must be the type info of `T`.
    unsafe fn dynamic_cast<T>(&self, target: *const u8) -> Option<&T> {
        // SAFETY: this is an object of the first type. The result is null or a `T` that is part of the
        // same object.
        unsafe { __dynamic_cast(self.as_ptr(), &raw const TI_COLLECTION_BASE, target, 0).cast::<T>().as_ref() }
    }
}

extern "C" {
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm3LstINS_5MixedEEE"]
    static TI_LST_MIXED: u8;
    #[link_name = "_ZTIN5realm7LstBaseE"]
    static TI_LST_BASE: u8;
    #[link_name = "_ZTIN5realm6LnkLstE"]
    static TI_LNK_LST: u8;
    #[link_name = "_ZTIN5realm7SetBaseE"]
    static TI_SET_BASE: u8;
    #[link_name = "_ZTIN5realm10DictionaryE"]
    static TI_DICTIONARY: u8;
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

/// A `std::unique_ptr` to a [`ListBase`] or a [`SetBase`].
pub(crate) struct UniqueCollection<T>(NonNull<T>);

impl<T> UniqueCollection<T> {
    /// # Safety
    /// `collection` must be from C++ `new`, with a class that has `T` at its start. This owns it now.
    pub(crate) unsafe fn from_raw(collection: *mut u8) -> Self {
        UniqueCollection(NonNull::new(collection.cast()).expect("the collection is not null"))
    }

    /// `release()`
    pub(crate) fn into_raw(self) -> *mut u8 {
        core::mem::ManuallyDrop::new(self).0.as_ptr().cast()
    }
}

impl<T> Deref for UniqueCollection<T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this owns the collection.
        unsafe { self.0.as_ref() }
    }
}

impl<T> Drop for UniqueCollection<T> {
    fn drop(&mut self) {
        /// The deleting destructor is the second function in the vtable.
        const DELETE: usize = 8;
        let this = self.0.as_ptr().cast::<u8>();
        // SAFETY: this owns the collection, which is not used again.
        unsafe { vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(this, DELETE)(this) }
    }
}

/// The start of the vtable of a `CollectionParent`, with the slots that a collection calls.
#[repr(C)]
struct ParentVTable {
    get_path: unsafe extern "C-unwind" fn(*const u8) -> FullPath,
    get_short_path: unsafe extern "C-unwind" fn(*const u8) -> Path,
    get_col_key: unsafe extern "C-unwind" fn(*const u8) -> i64,
    get_stable_path: unsafe extern "C-unwind" fn(*const u8) -> LocalVec<u64>,
    add_index: unsafe extern "C-unwind" fn(*const u8, &mut Path, &u64),
    _find_index: *const u8,
    get_table: unsafe extern "C-unwind" fn(*const u8) -> TableRef,
    update_content_version: unsafe extern "C-unwind" fn(*const u8),
    _slots: [*const u8; 2],
    update_if_needed: unsafe extern "C-unwind" fn(*const u8) -> UpdateStatus,
    get_object: unsafe extern "C-unwind" fn(*const u8) -> *const Obj,
    get_collection_ref: unsafe extern "C-unwind" fn(*const u8, u64, CollectionType) -> usize,
    check_collection_ref: unsafe extern "C-unwind" fn(*const u8, u64, CollectionType) -> bool,
    set_collection_ref: unsafe extern "C-unwind" fn(*const u8, u64, usize, CollectionType),
    parent_version: unsafe extern "C-unwind" fn(*const u8) -> u32,
}
const _: () = {
    assert!(offset_of!(ParentVTable, get_path) == L::CollectionParent_get_path_VSLOT);
    assert!(offset_of!(ParentVTable, get_short_path) == L::CollectionParent_get_short_path_VSLOT);
    assert!(offset_of!(ParentVTable, get_stable_path) == L::CollectionParent_get_stable_path_VSLOT);
    assert!(offset_of!(ParentVTable, add_index) == L::CollectionParent_add_index_VSLOT);
    assert!(offset_of!(ParentVTable, check_collection_ref) == L::CollectionParent_check_collection_ref_VSLOT);
    assert!(offset_of!(ParentVTable, set_collection_ref) == L::CollectionParent_set_collection_ref_VSLOT);
    assert!(offset_of!(ParentVTable, get_table) == L::CollectionParent_get_table_VSLOT);
    assert!(offset_of!(ParentVTable, update_content_version) == L::CollectionParent_update_content_version_VSLOT);
    assert!(offset_of!(ParentVTable, update_if_needed) == L::CollectionParent_update_if_needed_VSLOT);
    assert!(offset_of!(ParentVTable, get_object) == L::CollectionParent_get_object_VSLOT);
    assert!(offset_of!(ParentVTable, get_collection_ref) == L::CollectionParent_get_collection_ref_VSLOT);
    assert!(offset_of!(ParentVTable, parent_version) == L::CollectionParent_parent_version_VSLOT);
};

/// The `CollectionParent` part of an object: the object or the collection that has the collection.
#[repr(C)]
pub(crate) struct CollectionParent {
    vptr: Cell<*const ParentVTable>,
    weak_self: Cell<[*mut u8; 2]>,
    level: u8,
}
const _: () = {
    assert!(size_of::<CollectionParent>() == L::CollectionParent_SIZE);
    assert!(offset_of!(CollectionParent, level) == L::CollectionParent_m_level);
};

impl CollectionParent {
    /// `CollectionParent(level)`, with the vptr of the derived class.
    pub(crate) fn new(vptr: *const u8, level: u8) -> Self {
        CollectionParent { vptr: Cell::new(vptr.cast()), weak_self: Cell::new([null_mut(); 2]), level }
    }

    pub(crate) fn set_vptr(&self, vptr: *const u8) {
        self.vptr.set(vptr.cast());
    }

    /// `weak_from_this().lock()`: `None` if no `shared_ptr` owns the object.
    pub(crate) fn shared_from_this(&self) -> Option<SharedPtr> {
        let [object, control] = self.weak_self.get();
        // SAFETY: the weak pointer is null or has a reference to its block. If this adds one to the
        // object, it is that of the result.
        unsafe {
            (!control.is_null() && sp_add_ref_lock(control)).then(|| SharedPtr::from_raw([object, control]))
        }
    }

    /// `get_level()`: how deep the collection is nested.
    pub(crate) fn level(&self) -> u8 {
        self.level
    }

    pub(crate) fn set_level(&mut self, level: u8) {
        self.level = level;
    }

    /// `check_level()`
    pub(crate) fn check_level(&self) {
        const MAX_LEVEL: u8 = 100;
        if self.level >= MAX_LEVEL {
            throw(Class::LogicError, code::LimitExceeded, b"Max nesting level reached");
        }
    }

    fn vtable(&self) -> &'static ParentVTable {
        // SAFETY: the vptr of a constructed object is that of its class.
        unsafe { &*self.vptr.get() }
    }

    pub(crate) fn as_ptr(&self) -> *const u8 {
        core::ptr::from_ref(self).cast()
    }

    /// `get_path()`
    fn path(&self) -> FullPath {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().get_path)(self.as_ptr()) } // Throws
    }

    /// `get_short_path()`
    fn short_path(&self) -> Path {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().get_short_path)(self.as_ptr()) } // Throws
    }

    /// `get_stable_path()`
    fn stable_path(&self) -> LocalVec<u64> {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().get_stable_path)(self.as_ptr()) } // Throws
    }

    /// `add_index(path, index)`: adds the element with this index to `path`.
    fn add_index(&self, path: &mut Path, index: u64) {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().add_index)(self.as_ptr(), path, &index) } // Throws
    }

    /// `get_col_key()`
    fn col_key(&self) -> i64 {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().get_col_key)(self.as_ptr()) }
    }

    /// `check_collection_ref(index, type)`: whether the index has a collection of this type.
    fn has_collection(&self, index: u64, collection_type: CollectionType) -> bool {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().check_collection_ref)(self.as_ptr(), index, collection_type) }
    }

    /// `set_collection_ref(index, ref, type)`
    fn set_collection_ref(&self, index: u64, r#ref: usize, collection_type: CollectionType) {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().set_collection_ref)(self.as_ptr(), index, r#ref, collection_type) } // Throws
    }

    /// `update_if_needed()`
    fn update_if_needed(&self) -> UpdateStatus {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().update_if_needed)(self.as_ptr()) } // Throws
    }

    /// `parent_version()`
    fn parent_version(&self) -> u32 {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().parent_version)(self.as_ptr()) }
    }

    /// `update_content_version()`
    fn update_content_version(&self) {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().update_content_version)(self.as_ptr()) }
    }

    /// `get_table()`
    fn table(&self) -> TableRef {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().get_table)(self.as_ptr()) } // Throws
    }

    /// `get_object()`
    fn object(&self) -> &Obj {
        // SAFETY: the slot has this signature. The object of a parent is valid as long as the parent.
        unsafe { &*(self.vtable().get_object)(self.as_ptr()) } // Throws
    }

    /// `get_collection_ref(index, type)`
    fn collection_ref(&self, index: u64, collection_type: CollectionType) -> usize {
        // SAFETY: the slot has this signature.
        unsafe { (self.vtable().get_collection_ref)(self.as_ptr(), index, collection_type) } // Throws
    }
}

/// `ObjCollectionParent`: an `Obj` that is the parent of a collection.
#[repr(C)]
struct ObjCollectionParent {
    parent: CollectionParent,
    obj: UnsafeCell<Obj>,
}
const _: () = {
    assert!(size_of::<ObjCollectionParent>() == L::ObjCollectionParent_SIZE);
    assert!(offset_of!(ObjCollectionParent, obj) == L::ObjCollectionParent_OBJ_BASE);
};

impl ObjCollectionParent {
    fn new(obj: Obj, level: u8) -> Self {
        extern "C" {
            #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
            static VTABLE: [*const u8; 0];
        }
        // SAFETY: only the address of the vtable is taken. It has the slots, after 2 other words.
        let vptr = unsafe { (&raw const VTABLE).cast::<*const u8>().add(2) };
        let parent = CollectionParent::new(vptr.cast(), level);
        ObjCollectionParent { parent, obj: UnsafeCell::new(obj) }
    }
}

/// The part of a `CollectionBaseImpl<Interface>` that comes after the interface. It starts with
/// the `ArrayParent` base, which is the parent of the collection's tree.
///
/// The parent is null, or alive and of a class derived from `CollectionParent`. The allocator is
/// null or alive. C++ can change every field between two calls of the methods.
#[repr(C)]
pub(crate) struct CollectionBaseImpl {
    array_parent_vptr: Cell<*const u8>,
    obj_mem: ObjCollectionParent,
    col_parent: SharedPtr,
    index: u64,
    col_key: i64,
    content_version: Cell<u64>,
    last_content_version: Cell<u64>,
    parent_version: Cell<u32>,
    nullable: bool,
    parent: *const CollectionParent,
    alloc: *mut u8,
}

const _: () = {
    const DICTIONARY: usize = L::Dictionary_ARRAYPARENT_BASE;
    const SET: usize = L::SetImpl_m_obj_mem - offset_of!(CollectionBaseImpl, obj_mem);
    macro_rules! check {
        ($($field:ident $dictionary:ident $set:ident;)*) => {$(
            assert!(DICTIONARY + offset_of!(CollectionBaseImpl, $field) == L::$dictionary);
            assert!(SET + offset_of!(CollectionBaseImpl, $field) == L::$set);
        )*};
    }
    check! {
        obj_mem Dictionary_m_obj_mem SetImpl_m_obj_mem;
        col_parent Dictionary_m_col_parent SetImpl_m_col_parent;
        index Dictionary_m_index SetImpl_m_index;
        col_key Dictionary_m_col_key SetImpl_m_col_key;
        content_version Dictionary_m_content_version SetImpl_m_content_version;
        last_content_version Dictionary_m_last_content_version SetImpl_m_last_content_version;
        parent_version Dictionary_m_parent_version SetImpl_m_parent_version;
        nullable Dictionary_m_nullable SetImpl_m_nullable;
        parent Dictionary_m_parent SetImpl_m_parent;
        alloc Dictionary_m_alloc SetImpl_m_alloc;
    }
    assert!(size_of::<CollectionBaseImpl>() == 0xb0);
};

impl CollectionBaseImpl {
    /// `CollectionBaseImpl(col_key)`: a collection without an owner. `vptr` is that of the
    /// `ArrayParent` base of the class.
    pub(crate) fn new(vptr: *const u8, col_key: i64) -> Self {
        CollectionBaseImpl {
            array_parent_vptr: Cell::new(vptr),
            obj_mem: ObjCollectionParent::new(Obj::null(), 0),
            col_parent: SharedPtr::null(),
            index: 0,
            col_key,
            content_version: Cell::new(0),
            last_content_version: Cell::new(0),
            parent_version: Cell::new(0),
            nullable: col_key & COL_NULLABLE != 0,
            parent: null_mut(),
            alloc: null_mut(),
        }
    }

    /// `CollectionBaseImpl()`: a collection without a column.
    pub(crate) fn empty(vptr: *const u8) -> Self {
        CollectionBaseImpl { nullable: false, ..Self::new(vptr, L::ColKey_null_value) }
    }

    /// `CollectionBaseImpl(parent, index)`: the collection that is an element of `parent`.
    ///
    /// # Safety
    /// `parent` must outlive the collection. Its object must have a table.
    pub(crate) unsafe fn in_parent(vptr: *const u8, parent: &CollectionParent, index: u64) -> Self {
        let obj = parent.object().clone();
        // SAFETY: same contract.
        let alloc = unsafe { obj_get_alloc(&obj) }; // Throws
        CollectionBaseImpl {
            obj_mem: ObjCollectionParent::new(obj, 0),
            index,
            nullable: false,
            parent,
            alloc,
            ..Self::new(vptr, parent.col_key())
        }
    }

    /// The copy constructor. The copy has the same owner, and is not up to date.
    ///
    /// # Safety
    /// `this` must be writable. The copy must stay in place, because it points to itself.
    pub(crate) unsafe fn copy_construct(this: *mut Self, other: &Self, vptr: *const u8) {
        // SAFETY: the object is a plain value, and nothing changes it now.
        let obj = unsafe { (*other.obj_mem.obj.get()).clone() };
        let copy = CollectionBaseImpl {
            obj_mem: ObjCollectionParent::new(obj, other.obj_mem.parent.level),
            col_parent: other.col_parent.clone(),
            index: other.index,
            nullable: other.nullable,
            alloc: other.alloc,
            ..Self::new(vptr, other.col_key)
        };
        // SAFETY: same contract. This takes only an address in the storage.
        unsafe {
            this.write(copy);
            let col_parent = (*this).col_parent.get();
            (*this).parent = if col_parent.is_null() {
                addr_of_mut!((*this).obj_mem.parent)
            } else {
                col_parent.cast()
            };
        }
    }

    /// `set_owner(obj, col_key)`: the collection of this column of the object.
    ///
    /// # Safety
    /// `this` must be constructed, and stay in place.
    pub(crate) unsafe fn set_owner(this: *mut Self, owner: &Obj, col_key: i64) {
        // SAFETY: same contract. The object is a plain value that is valid if it has a table.
        unsafe {
            *(*this).obj_mem.obj.get() = owner.clone();
            (*this).parent = addr_of_mut!((*this).obj_mem.parent);
            (*this).index = build_index(owner, col_key); // Throws
            if owner.truthy() {
                (*this).alloc = obj_get_alloc(owner); // Throws
            }
        }
    }

    /// `m_alloc = alloc`, for a collection whose owner has no table.
    ///
    /// # Safety
    /// `this` must be constructed. The allocator must outlive the collection.
    pub(crate) unsafe fn set_allocator(this: *mut Self, alloc: *mut u8) {
        // SAFETY: same contract.
        unsafe { (*this).alloc = alloc }
    }

    /// `set_owner(parent, index)`: the collection that is an element of `parent`.
    ///
    /// # Safety
    /// `this` must be constructed. `parent` must be a `shared_ptr<CollectionParent>` that is not
    /// null.
    pub(crate) unsafe fn set_owner_parent(this: *mut Self, parent: SharedPtr, index: u64) {
        // SAFETY: same contract. The object of the parent is a plain value that is valid if it has a
        // table.
        unsafe {
            let col_parent = parent.get().cast::<CollectionParent>();
            let owner = (*(*col_parent).object()).clone(); // Throws
            *(*this).obj_mem.obj.get() = owner.clone();
            (*this).col_parent = parent;
            (*this).parent = col_parent;
            (*this).index = index;
            if owner.truthy() {
                (*this).alloc = obj_get_alloc(&owner); // Throws
            }
            // The next access must read the collection.
            (*this).content_version.set(0);
        }
    }

    /// `operator=(other)`. The versions stay as they are.
    ///
    /// # Safety
    /// `this` must be constructed, stay in place, and not be `other`.
    pub(crate) unsafe fn assign(this: *mut Self, other: &Self) {
        // SAFETY: same contract.
        unsafe {
            *(*this).obj_mem.obj.get() = (*other.obj_mem.obj.get()).clone();
            (*this).obj_mem.parent.level = other.obj_mem.parent.level;
            let col_parent = other.col_parent.clone();
            (*this).parent = if col_parent.get().is_null() {
                addr_of_mut!((*this).obj_mem.parent)
            } else {
                col_parent.get().cast()
            };
            (*this).col_parent = col_parent;
            (*this).alloc = other.alloc;
            (*this).index = other.index;
            (*this).col_key = other.col_key;
            (*this).nullable = other.nullable;
        }
    }

    /// The destructor, for a derived class that has set the vptrs back to those of this class.
    ///
    /// # Safety
    /// `this` must be constructed. It is not used again.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract. The other fields need no destruction.
        unsafe {
            (*this).col_parent.reset();
            collection_parent_d2(addr_of_mut!((*this).obj_mem).cast());
        }
    }

    /// The `ArrayParent*` of this collection.
    pub(crate) fn array_parent(&self) -> *mut u8 {
        core::ptr::from_ref(self).cast_mut().cast()
    }

    pub(crate) fn set_vptr(&self, vptr: *const u8) {
        self.array_parent_vptr.set(vptr);
    }

    pub(crate) fn is_nullable(&self) -> bool {
        self.nullable
    }

    pub(crate) fn col_key(&self) -> i64 {
        self.col_key
    }

    /// `&get_obj()`: the object of the owner. It has no table if there is no owner.
    pub(crate) fn obj(&self) -> *const Obj {
        self.obj_mem.obj.get()
    }

    /// `get_obj().get_table()`
    pub(crate) fn obj_table(&self) -> TableRef {
        // SAFETY: the object is a plain value, and nothing changes it now.
        unsafe { (*self.obj()).table_ref() }
    }

    /// `get_path()`: where the collection is, from its table.
    pub(crate) fn path(&self) -> FullPath {
        let parent = self.parent();
        let mut path = parent.path(); // Throws
        parent.add_index(&mut path.path_from_top, self.index); // Throws
        path
    }

    /// `get_short_path()`: where the collection is in its object.
    pub(crate) fn short_path(&self) -> Path {
        let parent = self.parent();
        let mut path = parent.short_path(); // Throws
        parent.add_index(&mut path, self.index); // Throws
        path
    }

    /// `get_stable_path()`: as [`short_path`](Self::short_path), with indices that do not change
    /// when elements move.
    pub(crate) fn stable_path(&self) -> LocalVec<u64> {
        let mut path = self.parent().stable_path(); // Throws
        path.push(self.index); // Throws
        path
    }

    /// `is_attached()`: whether the owner has a place for the collection. This does not throw.
    pub(crate) fn is_attached(&self, collection_type: CollectionType) -> bool {
        let Some(parent) = self.try_parent() else { return false };
        let mut attached = false;
        try_catch_all(|| {
            let status = parent.update_if_needed(); // Throws
            if status == UpdateStatus::Updated {
                // The next access must read the collection.
                self.content_version.set(0);
            }
            attached = status != UpdateStatus::Detached && parent.has_collection(self.index, collection_type);
        });
        attached
    }

    /// `has_changed()`: whether the content is another than at the last call. `update` is the
    /// `update_if_needed()` of the class. This does not throw.
    pub(crate) fn has_changed(&self, update: impl FnOnce()) -> bool {
        // If the update throws, the answer is no. `try_catch_all` is true if it caught one.
        !try_catch_all(update) && {
            let version = self.content_version.get();
            self.last_content_version.replace(version) != version
        }
    }

    /// `parent_version()`
    pub(crate) fn parent_version(&self) -> u32 {
        self.parent_version.get()
    }

    /// `reset_content_version()`: the next access must read the collection.
    pub(crate) fn reset_content_version(&self) {
        self.content_version.set(0);
    }

    /// `get_owner_key()`
    pub(crate) fn owner_key(&self) -> i64 {
        // SAFETY: the object is a plain value, and nothing changes it now.
        unsafe { (*self.obj_mem.obj.get()).key }
    }

    fn try_parent(&self) -> Option<&CollectionParent> {
        // SAFETY: the parent is null or alive.
        unsafe { self.parent.as_ref() }
    }

    /// `check_parent()`, then `*m_parent`
    fn parent(&self) -> &CollectionParent {
        self.try_parent()
            .unwrap_or_else(|| throw(Class::StaleAccessor, code::StaleAccessor, b"Collection has no owner"))
    }

    /// `get_alloc()`
    pub(crate) fn allocator(&self) -> *mut u8 {
        if self.alloc.is_null() {
            throw(Class::StaleAccessor, code::StaleAccessor, b"Allocator not set");
        }
        self.alloc
    }

    /// The counter of `Allocator::get_content_version()`.
    fn content_counter(&self) -> &AtomicU64 {
        // SAFETY: a collection with a parent has an allocator, which is alive.
        unsafe { &*self.allocator().add(L::Allocator_m_content_versioning_counter).cast() }
    }

    /// `get_update_status()`: whether the tree must be read again. The versions are then those of
    /// the parent.
    pub(crate) fn update_status(&self) -> UpdateStatus {
        let Some(parent) = self.try_parent() else { return UpdateStatus::Detached };
        let status = parent.update_if_needed(); // Throws
        if status == UpdateStatus::Detached {
            return status;
        }
        let content_version = self.content_counter().load(Ordering::Acquire);
        let parent_version = parent.parent_version();
        if self.content_version.get() == content_version && self.parent_version.get() == parent_version {
            return status;
        }
        self.content_version.set(content_version);
        self.parent_version.set(parent_version);
        UpdateStatus::Updated
    }

    /// `should_update()`. It throws if there is no owner any more.
    pub(crate) fn should_update(&self) -> bool {
        self.parent();
        match self.update_status() {
            UpdateStatus::Detached => {
                throw(Class::StaleAccessor, code::StaleAccessor, b"Parent no longer exists")
            }
            status => status == UpdateStatus::Updated,
        }
    }

    /// `update_content_version()`
    pub(crate) fn update_content_version(&self) {
        self.content_version.set(self.content_counter().load(Ordering::Acquire));
    }

    /// `bump_content_version()`
    pub(crate) fn bump_content_version(&self) {
        self.content_version.set(self.content_counter().fetch_add(1, Ordering::AcqRel) + 1);
        self.parent().update_content_version();
    }

    /// `bump_both_versions()`: of the content and of the storage.
    pub(crate) fn bump_both_versions(&self) {
        self.content_counter().fetch_add(1, Ordering::AcqRel);
        // SAFETY: the allocator is alive, as for the other counter.
        let storage_counter: &AtomicU64 =
            unsafe { &*self.allocator().add(L::Allocator_m_storage_versioning_counter).cast() };
        storage_counter.fetch_add(1, Ordering::AcqRel);
        self.parent().update_content_version();
    }

    /// `get_table_unchecked()`: the table of the owner.
    pub(crate) fn table(&self) -> &Table {
        let table = self.parent().table(); // Throws
        // SAFETY: the table of the parent is alive as long as the collection is used.
        unsafe { Table::from_ptr(table.table) }
    }

    /// `get_obj().get_target_table(col_key)`: the table that a column of links points to.
    pub(crate) fn target_table(&self) -> TableRef {
        // SAFETY: the object is valid.
        unsafe { get_target_table(self.obj_mem.obj.get(), self.col_key) } // Throws
    }

    /// `set_backlink(col_key, link)`: from the target of the link to the owner.
    pub(crate) fn set_backlink(&self, link: ObjLink) {
        self.parent().object().set_backlink(self.col_key, link) // Throws
    }

    /// `replace_backlink(col_key, old_link, new_link, state)`. If this is true, the objects in
    /// `state` must be removed.
    pub(crate) fn replace_backlink(&self, old_link: ObjLink, new_link: ObjLink, state: &mut CascadeState) -> bool {
        self.parent().object().replace_backlink(self.col_key, old_link, new_link, state) // Throws
    }

    /// `remove_backlink(col_key, link, state)`. The result is that of
    /// [`replace_backlink`](Self::replace_backlink).
    pub(crate) fn remove_backlink(&self, link: ObjLink, state: &mut CascadeState) -> bool {
        self.parent().object().remove_backlink(self.col_key, link, state) // Throws
    }

    /// `*get_table()`: the table of the owner. Throws if its accessor is for another table now.
    pub(crate) fn checked_table(&self) -> &Table {
        let table = self.parent().table(); // Throws
        // SAFETY: the table of the parent is alive as long as the collection is used.
        unsafe { Table::from_ref(&table) } // Throws
    }

    /// `get_replication()`
    pub(crate) fn replication(&self) -> Option<&Replication> {
        self.checked_table().repl() // Throws
    }

    /// `get_collection_ref()`
    pub(crate) fn collection_ref(&self, collection_type: CollectionType) -> usize {
        self.parent().collection_ref(self.index, collection_type) // Throws
    }

    /// `update_child_ref(ndx, ref)`: stores the ref of the collection in its owner.
    pub(crate) fn set_collection_ref(&self, r#ref: usize, collection_type: CollectionType) {
        self.parent().set_collection_ref(self.index, r#ref, collection_type) // Throws
    }

    /// `new BPlusTree<T>(get_alloc())` with this collection as its parent, for the collection to
    /// own. The allocator is checked after the allocation.
    pub(crate) fn new_tree<E: Bpt>(&self) -> *mut u8 {
        struct Block(*mut u8, usize);
        impl Drop for Block {
            fn drop(&mut self) {
                // SAFETY: the block is from `operator new`, and has this size.
                unsafe { operator_delete(self.0, self.1) }
            }
        }
        // SAFETY: the block has the size of the tree, which stays there.
        unsafe {
            let block = Block(operator_new(E::TREE_SIZE), E::TREE_SIZE); // Throws
            let alloc = self.allocator(); // Throws
            construct_tree::<E>(block.0, alloc);
            let tree = ManuallyDrop::new(block).0;
            TreeRef::from_ptr(tree).set_parent(self.array_parent(), 0);
            tree
        }
    }
}
