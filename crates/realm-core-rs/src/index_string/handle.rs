//! `StringIndex` for the table that owns it.

use core::marker::PhantomData;
use core::ptr::NonNull;

use super::{construct_index_array, fulltext, rtti, ClusterColumn, OwnedArray, StringIndex};
use crate::abi::array::{vtable_fn, ArrayPtr};
use crate::abi::layout as L;
use crate::collection_parent::elem::StrE;
use crate::cxx::operator_new;
use crate::lst::Lst;
use crate::types::{Mixed, StringData};

/// Storage for a new index, which is freed when dropped.
struct Storage(*mut StringIndex);
impl Storage {
    fn new() -> Self {
        // SAFETY: any size can be asked for.
        Storage(unsafe { operator_new(size_of::<StringIndex>()) }.cast()) // Throws
    }

    /// Constructs the index with its array.
    fn init(self, column: ClusterColumn, array: ArrayPtr) -> *mut StringIndex {
        let this = self.0;
        core::mem::forget(self);
        // SAFETY: the storage is that of an index.
        unsafe { this.write(StringIndex { vptr: rtti::string_index_vptr(), column, root_array: array, array }) };
        this
    }
}
impl Drop for Storage {
    fn drop(&mut self) {
        // SAFETY: the storage is from `operator new` with this size, and has no index.
        unsafe { crate::cxx::operator_delete(self.0.cast(), size_of::<StringIndex>()) }
    }
}

/// The `StringIndex` accessor of a column, which a table owns.
#[derive(Clone, Copy)]
pub(crate) struct Index<'a>(NonNull<StringIndex>, PhantomData<&'a StringIndex>);

impl<'a> Index<'a> {
    /// # Safety
    /// `this` must be null, or an index that is attached and stays alive during `'a`.
    pub(crate) unsafe fn from_ptr(this: *mut StringIndex) -> Option<Self> {
        NonNull::new(this).map(|this| Index(this, PhantomData))
    }

    /// `std::make_unique<StringIndex>(column, alloc)`: a new index with an empty node.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the index, which the caller owns.
    pub(crate) unsafe fn create(column: ClusterColumn, alloc: *const u8) -> *mut StringIndex {
        let storage = Storage::new(); // Throws
        // SAFETY: same contract.
        let array = unsafe { OwnedArray::create_node(alloc, true) }; // Throws
        storage.init(column, array.release())
    }

    /// `std::make_unique<StringIndex>(ref, parent, ndx_in_parent, column, alloc)`
    ///
    /// # Safety
    /// As for [`Self::create`]. `ref` must be that of an index, and be in `parent` at `ndx`.
    pub(crate) unsafe fn attach(
        r#ref: usize,
        parent: *mut u8,
        ndx: usize,
        column: ClusterColumn,
        alloc: *const u8,
    ) -> *mut StringIndex {
        let storage = Storage::new(); // Throws
        // SAFETY: same contract.
        unsafe {
            let array = operator_new(L::Array_SIZE); // Throws
            construct_index_array(array, alloc);
            let array = ArrayPtr(array);
            let this = storage.init(column, array);
            array.init_from_ref(r#ref);
            array.set_parent(parent, ndx);
            this
        }
    }

    /// `delete this`
    ///
    /// # Safety
    /// `this` must be null or a new index, and is not used again.
    pub(crate) unsafe fn delete(this: *mut StringIndex) {
        if !this.is_null() {
            // SAFETY: same contract.
            unsafe { rtti::string_index_d0(this) }
        }
    }

    fn root(self) -> ArrayPtr {
        // SAFETY: the index is alive.
        unsafe { (*self.0.as_ptr()).root_array }
    }

    /// `get_ref()`
    pub(crate) fn node_ref(self) -> usize {
        // SAFETY: the array is attached.
        unsafe { self.root().r#ref() }
    }

    /// `set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// `parent` must be the array that has the ref of this index at `ndx`, and outlive it.
    pub(crate) unsafe fn set_parent(self, parent: *mut u8, ndx: usize) {
        // SAFETY: same contract.
        unsafe { self.root().set_parent(parent, ndx) }
    }

    /// `update_from_parent()`: attaches the index to the ref in its parent.
    pub(crate) fn update_from_parent(self) {
        // SAFETY: the parent is alive and has the ref of the index.
        unsafe { self.root().init_from_parent() }
    }

    /// `refresh_accessor_tree(column)`: [`Self::update_from_parent`], and sets the column.
    pub(crate) fn refresh(self, column: ClusterColumn) {
        self.update_from_parent();
        // SAFETY: the index is alive.
        unsafe { (*self.0.as_ptr()).column = column };
    }

    /// `destroy()`: frees the nodes. The index can then only be deleted.
    pub(crate) fn destroy(self) {
        // SAFETY: the array is attached.
        unsafe { self.root().destroy_deep() }
    }

    /// `insert(ObjKey, const Mixed&)`
    pub(crate) fn insert(self, key: i64, value: &Mixed) {
        // SAFETY: the index is attached.
        unsafe { fulltext::insert(self.0.as_ptr(), key, value) } // Throws
    }

    /// `set(ObjKey, const Mixed&)`: replaces the entry of an object.
    pub(crate) fn set(self, key: i64, value: &Mixed) {
        let this = self.0.as_ptr().cast::<u8>();
        // SAFETY: the index is attached. This is the slot of the function, with its parameters.
        unsafe {
            vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, i64, &Mixed)>(this, 0x18)(this, key, value) // Throws
        }
    }

    /// `erase_string(ObjKey, StringData)`
    ///
    /// # Safety
    /// The index must have the entry, and the data of the string must be readable.
    pub(crate) unsafe fn erase_string(self, key: i64, value: StringData) {
        // SAFETY: same contract. The index is attached.
        unsafe { super::modify::erase_string(self.0.as_ptr(), key, value) } // Throws
    }

    /// `erase_list(ObjKey, const Lst<String>&)`: the entries of a list, which the index must have.
    pub(crate) fn erase_list(self, key: i64, list: &Lst<StrE>) {
        // SAFETY: the index is attached.
        unsafe { fulltext::erase_list(self.0.as_ptr(), key, list) } // Throws
    }

    /// `erase(ObjKey)`
    pub(crate) fn erase(self, key: i64) {
        // SAFETY: the index is attached.
        unsafe { fulltext::erase(self.0.as_ptr(), key) } // Throws
    }

    /// `clear()`
    pub(crate) fn clear(self) {
        // SAFETY: the index is attached.
        unsafe { super::clear(self.0.as_ptr()) } // Throws
    }

    /// `find_first(const Mixed&)`
    pub(crate) fn find_first(self, value: &Mixed) -> Option<i64> {
        // SAFETY: the index is attached.
        let key = unsafe { super::find::si_find_first(self.0.as_ptr(), value) }; // Throws
        (key != super::NULL_KEY).then_some(key)
    }

    /// `count(value)`
    pub(crate) fn count(self, value: &Mixed) -> usize {
        const INDEX_COUNT: usize = 0x38;
        type Count = unsafe extern "C-unwind" fn(*mut u8, *const Mixed) -> usize;
        let this = self.0.as_ptr().cast::<u8>();
        // SAFETY: the index is attached. The slot is that of `size_t count(const Mixed&) const`.
        unsafe { vtable_fn::<Count>(this, INDEX_COUNT)(this, value) } // Throws
    }

    /// `has_duplicate_values()`
    pub(crate) fn has_duplicate_values(self) -> bool {
        // SAFETY: the index is attached.
        unsafe { super::has_duplicate_values(self.0.as_ptr()) }
    }

    /// `insert_bulk`: adds the values of a cluster.
    ///
    /// # Safety
    /// As for [`fulltext::insert_bulk`].
    pub(crate) unsafe fn insert_bulk(self, keys: *const u8, key_offset: u64, len: usize, values: *const u8) {
        // SAFETY: same contract.
        unsafe { fulltext::insert_bulk(self.0.as_ptr(), keys, key_offset, len, values) } // Throws
    }

    /// `insert_bulk_list`: adds the strings of the lists of a cluster.
    ///
    /// # Safety
    /// As for [`fulltext::insert_bulk_list`].
    pub(crate) unsafe fn insert_bulk_list(self, keys: *const u8, key_offset: u64, len: usize, refs: *mut u8) {
        // SAFETY: same contract.
        unsafe { fulltext::insert_bulk_list(self.0.as_ptr(), keys, key_offset, len, refs) } // Throws
    }
}
