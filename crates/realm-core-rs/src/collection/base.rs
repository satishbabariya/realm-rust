//! `CollectionBaseImpl<Interface>`: the state that lists, sets and dictionaries share. It says
//! which column or element of which object the collection is, and when the accessor was last
//! brought up to date.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::{Cell, UnsafeCell};
use core::mem::offset_of;
use core::ptr::{addr_of_mut, null_mut};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::abi::layout as L;
use crate::collection_parent::collection_parent_d2;
use crate::error_codes::code;
use crate::obj::Obj;
use crate::replication::handle::Replication;
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::throw::{throw, Class};
use crate::types::TableRef;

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
    Set = L::CollectionType_Set,
}

/// The start of the vtable of a `CollectionParent`, with the slots that a collection calls.
#[repr(C)]
struct ParentVTable {
    _path_slots: [*const u8; 6],
    get_table: unsafe extern "C-unwind" fn(*const u8) -> TableRef,
    update_content_version: unsafe extern "C-unwind" fn(*const u8),
    _slots: [*const u8; 2],
    update_if_needed: unsafe extern "C-unwind" fn(*const u8) -> UpdateStatus,
    _get_object: *const u8,
    get_collection_ref: unsafe extern "C-unwind" fn(*const u8, u64, CollectionType) -> usize,
    _ref_slots: [*const u8; 2],
    parent_version: unsafe extern "C-unwind" fn(*const u8) -> u32,
}
const _: () = {
    assert!(offset_of!(ParentVTable, get_table) == L::CollectionParent_get_table_VSLOT);
    assert!(offset_of!(ParentVTable, update_content_version) == L::CollectionParent_update_content_version_VSLOT);
    assert!(offset_of!(ParentVTable, update_if_needed) == L::CollectionParent_update_if_needed_VSLOT);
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
    fn vtable(&self) -> &'static ParentVTable {
        // SAFETY: the vptr of a constructed object is that of its class.
        unsafe { &*self.vptr.get() }
    }

    fn as_ptr(&self) -> *const u8 {
        core::ptr::from_ref(self).cast()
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
        let parent =
            CollectionParent { vptr: Cell::new(vptr.cast()), weak_self: Cell::new([null_mut(); 2]), level };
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

    /// The copy constructor. The copy has the same owner, and is not up to date.
    ///
    /// # Safety
    /// `this` must be writable. The copy must stay in place, because it points to itself.
    pub(crate) unsafe fn copy_construct(this: *mut Self, other: &Self, vptr: *const u8) {
        // SAFETY: the object is a plain value, and nothing changes it now.
        let obj = unsafe { *other.obj_mem.obj.get() };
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

    /// `get_replication()`
    pub(crate) fn replication(&self) -> Option<&Replication> {
        let table = self.parent().table(); // Throws
        // SAFETY: the table of the parent is alive as long as the collection is used.
        unsafe { Table::from_ref(&table) }.repl() // Throws
    }

    /// `get_collection_ref()`
    pub(crate) fn collection_ref(&self, collection_type: CollectionType) -> usize {
        self.parent().collection_ref(self.index, collection_type) // Throws
    }
}
