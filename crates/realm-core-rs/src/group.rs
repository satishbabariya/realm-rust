//! Port of `realm/group.cpp`: `Group`, the root of the nodes of a Realm. It has the names and the refs of
//! the tables, and the accessors of the tables that are in use.
//!
//! The assertions are those of a release build. `verify()` is empty.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod accessors;
mod memory_streams;
mod tables;
mod top;
mod write;

use core::cell::{Cell, UnsafeCell};
use core::mem::offset_of;
use core::ptr::null_mut;

use self::accessors::TableAccessors;
pub(crate) use self::tables::throw_no_such_table;
pub(crate) use self::top::{
    fake_target_file_format, read_only_version_check, target_file_format_version, validate_top_array, HistoryVersion,
};
pub(crate) use self::write::HistoryPart;
use crate::abi::array::{create_static, vtable_fn, Array, ArrayCell, ArrayParent, ParentMethods, DestroyDeepGuard};
use crate::abi::layout as L;
use crate::alloc_slab::{Header, SlabAlloc};
use crate::array_string_short::ArrayStringShort;
use crate::db::ReadLockInfo;
use crate::mutex::Mutex;
use crate::rb_tree::RbTree;
use crate::replication::Replication;
use crate::serializer::throw_stale_accessor;
use crate::transact_log::parser::{has_schema_change, BlockStream};
use crate::transaction::Transaction;
use crate::unique_function::UniqueFunction;

/// `NodeHeader::type_Normal` and `type_HasRefs`
const TYPE_NORMAL: i32 = 0;
const TYPE_HAS_REFS: i32 = 2;

/// `Group`: the part of a `Transaction` that knows the tables. A reference to one is a promise that it is
/// constructed and stays in its place. Other pointers reach it at the same time, so all that changes is in a cell.
#[repr(C)]
pub struct Group {
    /// The parent of the top arrays of the tables. It is at the start, so a table gets its group from it.
    as_parent: ArrayParent,
    transaction: *const Transaction,
    alloc: Cell<*const SlabAlloc>,
    file_format_version: Cell<i32>,
    /// `m_top`. If it is attached, so are the next two.
    top: ArrayCell,
    /// The refs of the tables. A free slot has the tag for the next key, as a tagged integer.
    tables: ArrayCell,
    table_names: UnsafeCell<ArrayStringShort>,
    last_seen_mapping_version: Cell<u64>,
    accessors: TableAccessors,
    accessor_mutex: Mutex,
    num_tables: Cell<i32>,
    attached: Cell<bool>,
    is_writable: Cell<bool>,
    /// A `UniqueFunction` with a `const CascadeNotification&`.
    notify_handler: UnsafeCell<UniqueFunction>,
    schema_change_handler: UnsafeCell<UniqueFunction>,
    tables_to_clear: UnsafeCell<RbTree<u32>>,
}

/// A group as the parent of its tables. Their refs are in `tables`.
static GROUP_AS_PARENT: ParentMethods = ParentMethods::new(table_ref, update_table_ref);

/// The ref of the table `ndx`.
///
/// # Safety
/// `parent` must be at the start of an attached [`Group`].
unsafe extern "C-unwind" fn table_ref(parent: *const u8, ndx: usize) -> usize {
    // SAFETY: same contract.
    unsafe { &*parent.cast::<Group>() }.tables.get_ref(ndx)
}

/// Sets the ref of the table `ndx`.
///
/// # Safety
/// As for [`table_ref`].
unsafe extern "C-unwind" fn update_table_ref(parent: *mut u8, ndx: usize, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { &*parent.cast::<Group>() }.tables.set(ndx, r#ref as i64) // Throws
}

const _: () = assert!(offset_of!(Group, as_parent) == 0);

// ---------------------------------------------------------------------------
// The class
// ---------------------------------------------------------------------------

impl Group {
    /// `Group(alloc)`: a group that is not attached yet.
    ///
    /// # Safety
    /// `this` must be writable, and the group must stay in place. `alloc` must outlive it. The group must
    /// be a part of `transaction`.
    pub(crate) unsafe fn construct(this: *mut Self, transaction: *const Transaction, alloc: *const SlabAlloc) {
        macro_rules! init {
            ($($field:ident: $value:expr,)*) => {
                // SAFETY: same contract.
                unsafe { $((&raw mut (*this).$field).write($value);)* }
            };
        }
        init! {
            as_parent: ArrayParent::new(&GROUP_AS_PARENT),
            transaction: transaction,
            alloc: Cell::new(alloc),
            last_seen_mapping_version: Cell::new(0),
            accessors: TableAccessors::new(),
            accessor_mutex: Mutex::new(),
            num_tables: Cell::new(0),
            attached: Cell::new(false),
            is_writable: Cell::new(true),
            notify_handler: UnsafeCell::new(UniqueFunction::empty()),
            schema_change_handler: UnsafeCell::new(UniqueFunction::empty()),
        }
        // SAFETY: same contract. The parent of the arrays is in the same object. C++ leaves the version of
        // the file format as it is, and so does this.
        unsafe {
            Array::construct((&raw mut (*this).top).cast(), alloc.cast());
            Array::construct((&raw mut (*this).tables).cast(), alloc.cast());
            ArrayStringShort::construct((&raw mut (*this).table_names).cast(), alloc.cast());
            RbTree::<u32>::construct((&raw mut (*this).tables_to_clear).cast());

            // `init_array_parents()`
            let this = &*this;
            let parent = this.top.as_array_parent();
            this.table_names().set_parent(parent, L::Group_s_table_name_ndx);
            this.tables.set_parent(parent, L::Group_s_table_refs_ndx);
        }
    }

    /// The destructors of the members.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    unsafe fn destroy_members(this: *mut Self) {
        // SAFETY: same contract. The order is that of C++.
        unsafe {
            let this = &*this;
            RbTree::destroy(this.tables_to_clear.get(), |_| ());
            drop((*this.schema_change_handler.get()).take());
            drop((*this.notify_handler.get()).take());
            this.accessors.free();
        }
    }

    /// `~Group()`
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again. The same goes for its accessors.
    pub(crate) unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            let group = &*this;
            if group.top.is_attached() {
                group.detach();
            }
            Self::destroy_members(this);
        }
    }

    /// # Safety
    /// `this` must be null or a constructed `Group` that stays alive during `'a`.
    pub(crate) unsafe fn from_ptr<'a>(this: *const u8) -> Option<&'a Group> {
        // SAFETY: same contract.
        unsafe { this.cast::<Group>().as_ref() }
    }

    /// The group at an address, for code that is sure that there is one.
    ///
    /// # Safety
    /// As for [`from_ptr`](Self::from_ptr).
    pub(crate) unsafe fn at<'a>(this: *const u8) -> &'a Group {
        // SAFETY: same contract.
        unsafe { Self::from_ptr(this) }.expect("the group is not null")
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// `m_alloc`
    pub(crate) fn slab_alloc(&self) -> &SlabAlloc {
        // SAFETY: the allocator outlives the group.
        unsafe { &*self.alloc.get() }
    }

    /// `m_top`
    pub(crate) fn top(&self) -> &ArrayCell {
        &self.top
    }

    /// `m_tables`: the refs of the tables.
    pub(crate) fn tables(&self) -> &ArrayCell {
        &self.tables
    }

    /// `m_table_names`
    pub(crate) fn table_names(&self) -> &ArrayCell {
        // SAFETY: the array is constructed, and starts with its `Array`.
        unsafe { &*self.table_names.get().cast() }
    }

    fn is_attached(&self) -> bool {
        self.attached.get()
    }

    /// Throws `StaleAccessor` if the group is not attached.
    pub(crate) fn check_attached(&self) {
        if !self.is_attached() {
            throw_stale_accessor();
        }
    }

    fn is_writable(&self) -> bool {
        self.is_writable.get()
    }

    /// The transaction that this is a part of.
    fn transaction(&self) -> &Transaction {
        // SAFETY: `construct` has this contract. Nothing uses the group after the transaction is destroyed.
        unsafe { &*self.transaction }
    }

    /// `is_frozen()`
    fn is_frozen(&self) -> bool {
        self.transaction().is_frozen()
    }

    /// `get_repl()`: where the pointer to the replication is.
    fn repl_slot(&self) -> *const *mut u8 {
        self.transaction().repl_slot()
    }

    /// The replication, if there is one.
    fn repl(&self) -> Option<&Replication> {
        // SAFETY: the pointer is to a member of the transaction, or to `g_dummy_replication`.
        unsafe { Replication::from_ptr(*self.repl_slot()) }
    }

    /// `get_file_format_version()`
    pub(crate) fn file_format_version(&self) -> i32 {
        self.file_format_version.get()
    }

    /// `set_file_format_version(version)`
    pub(crate) fn set_file_format_version(&self, version: i32) {
        self.file_format_version.set(version);
    }

    /// The object of `m_notify_handler`, or null.
    fn notify_handler(&self) -> *mut u8 {
        // SAFETY: the function is constructed. Nothing changes it while this reads it.
        unsafe { (*self.notify_handler.get()).as_ptr().cast() }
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
        type Call = unsafe extern "C-unwind" fn(*mut u8, *const u8);
        const IMPL_CALL: usize = 0x10;
        let handler = self.notify_handler();
        assert!(!handler.is_null());
        // SAFETY: same contract. The handler is a live `UniqueFunction::Impl`, with its call in this slot.
        unsafe { vtable_fn::<Call>(handler, IMPL_CALL)(handler, notification) } // Throws
    }

    /// Sets what is called when the schema of the file has changed. This must not be done while it is called.
    pub(crate) fn set_schema_change_handler(&self, handler: UniqueFunction) {
        // SAFETY: the old handler is not in use.
        drop(unsafe { self.schema_change_handler.replace(handler) });
    }

    fn schema_change_handler(&self) -> &UniqueFunction {
        // SAFETY: the function is constructed. The user of the group must not replace it in a call to it.
        unsafe { &*self.schema_change_handler.get() }
    }
}

// ---------------------------------------------------------------------------
// Attaching and detaching
// ---------------------------------------------------------------------------

/// Frees the node of an array, but none below it, unless released.
struct DestroyGuard<'a>(&'a ArrayCell);

impl DestroyGuard<'_> {
    fn release(self) {
        core::mem::forget(self)
    }
}

impl Drop for DestroyGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: the node is new, and nothing has its ref.
        unsafe { self.0.destroy() }
    }
}

/// What to do about a file without a top array.
#[derive(Clone, Copy, PartialEq)]
enum Missing {
    /// Make an empty group.
    Create,
    /// Stay without arrays.
    Leave,
}

impl Group {
    /// `attach(top_ref, writable, create_group_when_missing, file_size, version)`
    ///
    /// # Safety
    /// `top_ref` must be 0 or the ref of the top array of a group in the allocator. The nodes must stay there
    /// while the group is attached.
    unsafe fn attach(&self, top_ref: usize, writable: bool, missing: Missing, file_size: usize, version: u64) {
        self.tables.detach();
        self.table_names().detach();
        self.is_writable.set(writable);
        if top_ref != 0 {
            // SAFETY: same contract. The top array has the refs of the other two.
            unsafe {
                self.top.init_from_ref(top_ref);
                validate_top_array(&self.top, self.slab_alloc(), Some(file_size as u64), Some(version)); // Throws
                self.attach_children();
            }
        } else if missing == Missing::Create {
            self.create_empty_group(); // Throws
        }
        self.attached.set(true);
        self.count_tables();
        self.resize_accessors(if self.tables.is_attached() { self.tables.len() } else { 0 }); // Throws
    }

    /// `init_from_parent()` for `m_table_names` and `m_tables`.
    ///
    /// # Safety
    /// The top array must be attached to that of a group.
    unsafe fn attach_children(&self) {
        // SAFETY: same contract.
        unsafe {
            self.table_names().as_ptr().init_from_parent();
            self.tables.as_ptr().init_from_parent();
        }
    }

    /// `attach_shared(top_ref, file_size, writable, version)`: attaches it to a version of the file.
    ///
    /// # Safety
    /// The version must stay in the file while the group is attached. If it is to be writable, this
    /// thread must have the write lock.
    pub(crate) unsafe fn attach_shared(&self, lock: &ReadLockInfo, writable: bool) {
        self.slab_alloc().update_reader_view(lock.file_size as usize); // Throws
        self.update_allocator_wrappers(writable);
        let missing = if writable { Missing::Create } else { Missing::Leave };
        let (top_ref, file_size) = (lock.top_ref as usize, lock.file_size as usize);
        // SAFETY: same contract.
        unsafe { self.attach(top_ref, writable, missing, file_size, lock.version) } // Throws
    }

    /// `update_refs(top_ref)`: attaches it to a version with the same tables and columns.
    ///
    /// # Safety
    /// As for [`attach`](Self::attach), and `top_ref` must not be 0.
    unsafe fn update_refs(&self, top_ref: usize) {
        // SAFETY: same contract.
        unsafe {
            self.top.init_from_ref(top_ref);
            self.attach_children();
        }
        self.update_accessors_from_parent();
    }

    /// `remap_and_update_refs(top_ref, file_size, writable)`: attaches it to the version that it wrote.
    ///
    /// # Safety
    /// As for [`attach_shared`](Self::attach_shared).
    pub(crate) unsafe fn remap_and_update_refs(&self, lock: &ReadLockInfo, writable: bool) {
        self.slab_alloc().update_reader_view(lock.file_size as usize); // Throws
        self.update_allocator_wrappers(writable);
        self.last_seen_mapping_version.set(self.slab_alloc().mapping_version());
        // SAFETY: same contract.
        unsafe { self.update_refs(lock.top_ref as usize) }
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
        let has_handler = !self.schema_change_handler().is_empty();
        let schema_changed = input.is_some_and(|input| has_handler && has_schema_change(input)); // Throws
        self.top.detach();
        // SAFETY: same contract.
        unsafe { self.attach(top_ref as usize, writable, Missing::Leave, usize::MAX, u64::MAX) }; // Throws
        self.refresh_dirty_accessors(); // Throws
        if schema_changed && !self.schema_change_handler().is_empty() {
            self.schema_change_handler().call(); // Throws
        }
    }

    /// `detach()`: the accessors can not be used after this.
    pub(crate) fn detach(&self) {
        self.detach_table_accessors(); // Throws
        self.accessors.clear();
        self.table_names().detach();
        self.tables.detach();
        self.top.detach();
        self.attached.set(false);
    }

    /// Makes the nodes of an empty group, if there are none. The group must be in a write transaction.
    pub(crate) fn create_if_missing(&self) {
        if !self.top.is_attached() {
            self.create_empty_group(); // Throws
        }
    }

    /// `create_empty_group()`
    fn create_empty_group(&self) {
        let (top, names) = (&self.top, self.table_names());
        top.create(TYPE_HAS_REFS, false, 0, 0); // Throws
        // SAFETY: if this throws, nothing uses the nodes.
        let top_guard = unsafe { DestroyDeepGuard::new(top) };
        // SAFETY: the allocator is that of the array.
        unsafe {
            let multiply = L::NodeHeader_wtype_Multiply;
            names.init_from_mem(create_static(TYPE_NORMAL, false, multiply, 0, 0, names.allocator())); // Throws
        }
        let guard = DestroyGuard(names);
        top.push(names.node_ref() as i64); // Throws
        guard.release();

        self.tables.create(TYPE_HAS_REFS, false, 0, 0); // Throws
        let guard = DestroyGuard(&self.tables);
        top.push(self.tables.node_ref() as i64); // Throws
        guard.release();

        // The size of the file, as a tagged integer.
        top.push((size_of::<Header>() as i64) << 1 | 1); // Throws
        top_guard.release();
    }

}

/// `group`, or null.
pub(crate) fn group_ptr(group: Option<&Group>) -> *mut u8 {
    group.map_or(null_mut(), Group::as_ptr)
}
