//! `Group` as a type, for the code that uses one through its public members.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::mem::offset_of;
use core::ptr::null_mut;

use super::{
    add_table_with_primary_key, advance_transact, attach_shared, check_attached, check_table_name_uniqueness,
    clear_history, create_empty_group, do_add_table, do_get_table, do_get_table_by_name, flush_accessors_for_commit,
    get_file_format_version, get_history_schema_version, get_object, get_sync_file_id, group_detach,
    group_key2ndx_checked, group_size, prepare_top_for_history, remap_and_update_refs, set_file_format_version,
    table_key_iterator_deref, table_key_iterator_inc, update_allocator_wrappers, validate, FAKE_TARGET_FILE_FORMAT,
};
use crate::abi::array::{vtable_fn, ArrayCell};
use crate::abi::layout as L;
use crate::alloc_slab::handle::SlabAlloc;
use crate::bplustree::TreeRef;
use crate::db::ReadLockInfo;
use crate::libstdcxx::LocalVec;
use crate::obj::Obj;
use crate::rb_tree::RbTree;
use crate::table::Table;
use crate::table_ref::table_ref_unsafe_create;
use crate::transact_log::parser::BlockStream;
use crate::types::{ObjLink, StringData, TableRef};

/// A C++ `Group`. A reference to one is a promise that it is constructed and that it outlives the
/// reference. Other pointers reach it at the same time, so all of it is a cell.
#[repr(C, align(8))]
pub struct Group(UnsafeCell<[u8; L::Group_SIZE]>);

/// Where the top array of a group has the size of the file and the version of the history, as tagged
/// integers.
const FILE_SIZE_NDX: usize = 2;
const HISTORY_VERSION_NDX: usize = 9;

impl Group {
    /// # Safety
    /// `this` must be null or a constructed `Group` that stays alive during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> Option<&'a Group> {
        // SAFETY: same contract.
        unsafe { this.cast::<Group>().as_ref() }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.get().cast()
    }

    /// `key2ndx_checked(TableKey)`. Throws if there is no such table.
    pub(crate) fn table_ndx(&self, key: u32) -> usize {
        // SAFETY: the group is valid.
        unsafe { group_key2ndx_checked(self.as_ptr(), key) } // Throws
    }

    /// `get_table_unchecked(TableKey)`. Throws if there is no such table.
    pub(crate) fn table(&self, key: u32) -> &Table {
        // SAFETY: the group is valid, and has a table at this index. Accessors live as long as it.
        unsafe { Table::from_ptr(do_get_table(self.as_ptr(), self.table_ndx(key))) } // Throws
    }

    /// `get_table(TableKey)`. Throws if the group is not attached or there is no such table.
    pub(crate) fn table_ref(&self, key: u32) -> TableRef {
        self.check_attached(); // Throws
        // SAFETY: the group is valid, and has a table at this index.
        unsafe { table_ref_unsafe_create(do_get_table(self.as_ptr(), self.table_ndx(key))) } // Throws
    }

    /// `*get_table(TableKey)`. Throws as [`table_ref`](Self::table_ref).
    pub(crate) fn attached_table(&self, key: u32) -> &Table {
        // SAFETY: the table is one of the group. Accessors live as long as it.
        unsafe { Table::from_ref(&self.table_ref(key)) } // Throws
    }

    /// `get_object(ObjLink)`. Throws if there is no such table or object.
    pub(crate) fn object(&self, link: ObjLink) -> Obj {
        let mut object = Obj::null();
        // SAFETY: the group is valid, and the function writes the object.
        unsafe { get_object((&raw mut object).cast(), self.as_ptr(), link) }; // Throws
        object
    }

    /// `validate(ObjLink)`. Throws if nothing can link to the object. A link to no table is valid.
    pub(crate) fn validate(&self, link: ObjLink) {
        // SAFETY: the group is valid.
        unsafe { validate(self.as_ptr(), link) } // Throws
    }

    /// `get_table(StringData)`: null if there is no such table. Throws if the group is not attached.
    pub(crate) fn table_ref_by_name(&self, name: StringData) -> TableRef {
        // SAFETY: the group is valid, and has the table that it returns.
        unsafe {
            check_attached(self.as_ptr()); // Throws
            table_ref_unsafe_create(do_get_table_by_name(self.as_ptr(), name.data, name.size)) // Throws
        }
    }

    /// `add_table(name, type)`. Throws if there is a table with this name.
    pub(crate) fn add_table(&self, name: StringData, table_type: u8) {
        // SAFETY: the group is valid.
        unsafe {
            check_attached(self.as_ptr()); // Throws
            check_table_name_uniqueness(self.as_ptr(), name); // Throws
            do_add_table(self.as_ptr(), name, table_type.into(), 1); // Throws
        }
    }

    /// `add_table_with_primary_key(name, pk_type, pk_name, nullable, type)`. Throws as
    /// [`add_table`](Self::add_table).
    pub(crate) fn add_table_with_primary_key(
        &self,
        name: StringData,
        pk_type: i32,
        pk_name: StringData,
        nullable: bool,
        table_type: u8,
    ) {
        // SAFETY: the group is valid.
        unsafe {
            add_table_with_primary_key(self.as_ptr(), name, pk_type, pk_name, nullable.into(), table_type.into());
            // Throws
        }
    }

    /// The keys of the tables that `filter` accepts by their names.
    pub(crate) fn table_keys(&self, filter: impl Fn(StringData) -> bool) -> LocalVec<u32> {
        let mut keys = LocalVec::new();
        self.for_each_table_key(|key| {
            if filter(self.table_name(key)) {
                keys.push(key); // Throws
            }
        });
        keys
    }

    /// Calls `f` with the key of each table. `f` must not add or remove tables.
    pub(crate) fn for_each_table_key(&self, mut f: impl FnMut(u32)) {
        // SAFETY: the group is valid.
        let len = unsafe { group_size(self.as_ptr()) };
        let mut keys = TableKeyIterator { group: self, pos: 0, index_in_group: 0, key: L::TableKey_null_value };
        let iterator = (&raw mut keys).cast();
        for _ in 0..len {
            // SAFETY: the iterator has a valid group, and is not after its last table.
            unsafe {
                f(table_key_iterator_deref(iterator)); // Throws
                table_key_iterator_inc(iterator);
            }
        }
    }

    /// Throws `StaleAccessor` if the group is not attached.
    pub(crate) fn check_attached(&self) {
        // SAFETY: the group is valid.
        unsafe { check_attached(self.as_ptr()) } // Throws
    }

    /// `m_alloc`
    pub(crate) fn slab_alloc(&self) -> &SlabAlloc {
        // SAFETY: the group is valid, and has a pointer to its allocator at this offset.
        unsafe { &**self.as_ptr().add(L::Group_m_alloc).cast::<*const SlabAlloc>() }
    }

    /// `attach_shared(top_ref, file_size, writable, version)`: attaches it to a version of the file.
    ///
    /// # Safety
    /// The version must stay in the file while the group is attached. If it is to be writable, this
    /// thread must have the write lock.
    pub(crate) unsafe fn attach_shared(&self, version: &ReadLockInfo, writable: bool) {
        let ReadLockInfo { version, reader_idx, top_ref, file_size, .. } = *version;
        // SAFETY: same contract.
        unsafe {
            attach_shared(self.as_ptr(), top_ref as usize, file_size as usize, writable.into(), version, reader_idx)
            // Throws
        }
    }

    /// `remap_and_update_refs(top_ref, file_size, writable)`: attaches it to the version that it wrote.
    ///
    /// # Safety
    /// As for [`attach_shared`](Self::attach_shared).
    pub(crate) unsafe fn remap_and_update_refs(&self, version: &ReadLockInfo, writable: bool) {
        let (top_ref, file_size) = (version.top_ref as usize, version.file_size as usize);
        // SAFETY: same contract.
        unsafe { remap_and_update_refs(self.as_ptr(), top_ref, file_size, writable.into()) } // Throws
    }

    /// `detach()`: the accessors can not be used after this.
    pub(crate) fn detach(&self) {
        // SAFETY: the group is valid.
        unsafe { group_detach(self.as_ptr()) }
    }

    /// `flush_accessors_for_commit()`
    pub(crate) fn flush_accessors_for_commit(&self) {
        // SAFETY: the group is valid.
        unsafe { flush_accessors_for_commit(self.as_ptr()) } // Throws
    }

    /// `update_allocator_wrappers(writable)`: the tables get the state of the allocator.
    pub(crate) fn update_allocator_wrappers(&self, writable: bool) {
        // SAFETY: the group is valid.
        unsafe { update_allocator_wrappers(self.as_ptr(), writable.into()) }
    }

    /// `advance_transact(top_ref, in, writable)`: attaches it to a version, to which `input` has the
    /// changes.
    ///
    /// # Safety
    /// As for [`attach_shared`](Self::attach_shared), and the allocator must be at this version.
    pub(crate) unsafe fn advance_transact(
        &self,
        top_ref: u64,
        input: Option<&mut dyn BlockStream<'_>>,
        writable: bool,
    ) {
        // SAFETY: same contract.
        unsafe { advance_transact(self.as_ptr(), top_ref as usize, input, writable) } // Throws
    }

    /// Makes the nodes of an empty group, if there are none. The group must be in a write transaction.
    pub(crate) fn create_if_missing(&self) {
        if !self.top().is_attached() {
            // SAFETY: the group is valid, and has no nodes.
            unsafe { create_empty_group(self.as_ptr()) } // Throws
        }
    }

    /// The name of a table, which can be read until the group changes. Throws if there is no such
    /// table.
    pub(crate) fn table_name(&self, key: u32) -> StringData {
        // SAFETY: the group is valid, and has a name at this index.
        unsafe { crate::array_string_short::get(self.as_ptr().add(L::Group_m_table_names), self.table_ndx(key)) }
    }

    /// `m_top`
    pub(crate) fn top(&self) -> &ArrayCell {
        // SAFETY: the group is valid, and has the array at this offset.
        unsafe { &*self.as_ptr().add(L::Group_m_top).cast() }
    }

    /// `m_tables`: the refs of the tables.
    pub(crate) fn tables(&self) -> &ArrayCell {
        // SAFETY: as in `top`.
        unsafe { &*self.as_ptr().add(L::Group_m_tables).cast() }
    }

    /// `m_table_names`
    pub(crate) fn table_names(&self) -> &ArrayCell {
        // SAFETY: as in `top`. An `ArrayStringShort` starts with its `Array`.
        unsafe { &*self.as_ptr().add(L::Group_m_table_names).cast() }
    }

    /// `get_history_ref(top)`: the ref of the history in the top array of a group, or 0.
    pub(crate) fn history_ref_in(top: &ArrayCell) -> usize {
        if top.is_attached() && top.len() > L::Group_s_hist_type_ndx {
            top.get_ref(L::Group_s_hist_ref_ndx)
        } else {
            0
        }
    }

    /// The ref of the history of this group, or 0.
    pub(crate) fn history_ref(&self) -> usize {
        Self::history_ref_in(self.top())
    }

    /// `get_history_schema_version()`
    pub(crate) fn history_schema_version(&self) -> i32 {
        // SAFETY: the group is valid.
        unsafe { get_history_schema_version(self.as_ptr()) }
    }

    /// `set_history_schema_version(version)`. The group must be in a write transaction.
    pub(crate) fn set_history_schema_version(&self, version: i32) {
        let top = self.top();
        assert!(top.is_attached());
        while top.len() <= HISTORY_VERSION_NDX {
            top.push(0); // Throws
        }
        top.set(HISTORY_VERSION_NDX, (i64::from(version as u32) << 1) | 1); // Throws
    }

    /// `get_file_format_version()`
    pub(crate) fn file_format_version(&self) -> i32 {
        // SAFETY: the group is valid.
        unsafe { get_file_format_version(self.as_ptr()) }
    }

    /// `set_file_format_version(version)`
    pub(crate) fn set_file_format_version(&self, version: i32) {
        // SAFETY: the group is valid.
        unsafe { set_file_format_version(self.as_ptr(), version) }
    }

    /// `clear_history()`. The group must be in a write transaction.
    pub(crate) fn clear_history(&self) {
        // SAFETY: the group is valid.
        unsafe { clear_history(self.as_ptr()) } // Throws
    }

    /// `get_logical_file_size(top)`: the size of the file, from the top array of a group, or 0.
    pub(crate) fn logical_file_size_in(top: &ArrayCell) -> usize {
        if top.is_attached() && top.len() > FILE_SIZE_NDX {
            (top.get(FILE_SIZE_NDX) as u64 >> 1) as usize
        } else {
            0
        }
    }

    /// `get_logical_file_size()`
    pub(crate) fn logical_file_size(&self) -> usize {
        Self::logical_file_size_in(self.top())
    }

    /// `prepare_top_for_history(type, schema_version, file_ident)`. The group must be in a write
    /// transaction.
    pub(crate) fn prepare_top_for_history(&self, r#type: i32, schema_version: i32, file_ident: u64) {
        assert!(self.top().is_attached());
        // SAFETY: the group is valid.
        unsafe { prepare_top_for_history(self.as_ptr(), r#type, schema_version, file_ident) } // Throws
    }

    /// Makes the group the parent of the root of its history.
    ///
    /// # Safety
    /// `root` must not be used after the group is destroyed.
    pub(crate) unsafe fn set_history_parent(&self, root: TreeRef<'_>) {
        // SAFETY: same contract.
        unsafe { root.set_parent(self.top().as_array_parent(), L::Group_s_hist_ref_ndx) }
    }

    /// `get_sync_file_id()`
    pub(crate) fn sync_file_id(&self) -> u64 {
        // SAFETY: the group is valid.
        unsafe { get_sync_file_id(self.as_ptr()) }
    }

    /// The object of `m_notify_handler`, or null.
    fn notify_handler(&self) -> *mut u8 {
        // SAFETY: the group is valid, and has the pointer at this offset.
        unsafe { *self.as_ptr().add(L::Group_m_notify_handler_impl).cast() }
    }

    /// `has_cascade_notification_handler()`
    pub(crate) fn has_cascade_handler(&self) -> bool {
        !self.notify_handler().is_null()
    }

    /// `m_notify_handler(notification)`. There must be a handler.
    ///
    /// # Safety
    /// `notification` must be a `CascadeNotification`.
    pub(crate) unsafe fn call_cascade_handler(&self, notification: *const u8) {
        const IMPL_CALL: usize = 0x10;
        let handler = self.notify_handler();
        assert!(!handler.is_null());
        // SAFETY: same contract. The handler is a live `UniqueFunction::Impl`, with its call in
        // this slot.
        unsafe {
            vtable_fn::<unsafe extern "C-unwind" fn(*mut u8, *const u8)>(handler, IMPL_CALL)(handler, notification)
            // Throws
        }
    }

    /// `m_tables_to_clear.insert(key)`
    pub(crate) fn add_table_to_clear(&self, key: u32) {
        // SAFETY: the group is valid. The `std::set` is at this offset, and stays in place.
        unsafe {
            let tables: *mut RbTree<u32> = self.as_ptr().add(L::Group_m_tables_to_clear).cast();
            RbTree::emplace(tables, |other| other.cmp(&key), |place| place.write(key)); // Throws
        }
    }
}

/// `TableKeyIterator`
#[repr(C)]
struct TableKeyIterator {
    group: *const Group,
    pos: usize,
    index_in_group: usize,
    key: u32,
}
const _: () = {
    assert!(size_of::<TableKeyIterator>() == L::TableKeyIterator_SIZE);
    assert!(offset_of!(TableKeyIterator, group) == L::TableKeyIterator_m_group);
    assert!(offset_of!(TableKeyIterator, pos) == L::TableKeyIterator_m_pos);
    assert!(offset_of!(TableKeyIterator, index_in_group) == L::TableKeyIterator_m_index_in_group);
    assert!(offset_of!(TableKeyIterator, key) == L::TableKeyIterator_m_table_key);
};

/// The file format that a test wants as the newest one.
pub(crate) fn fake_target_file_format() -> Option<i32> {
    // SAFETY: a test sets it before it opens a file.
    let [version, is_set] = unsafe { FAKE_TARGET_FILE_FORMAT };
    (is_set as u8 != 0).then_some(version)
}

/// `group`, or null.
pub(crate) fn group_ptr(group: Option<&Group>) -> *mut u8 {
    group.map_or(null_mut(), Group::as_ptr)
}
