//! Port of `realm/group.cpp`: `Group`, the root of the nodes of a Realm. It has the names and the refs of
//! the tables, and the accessors of the tables that are in use.
//!
//! The assertions are those of a release build. `verify()` is empty.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod accessors;
mod tables;
mod top;
mod write;

use core::ptr::NonNull;
use core::cell::{Cell, UnsafeCell};
use core::ptr::null_mut;

use self::accessors::TableAccessors;
pub(crate) use self::tables::throw_no_such_table;
pub(crate) use self::top::{
    fake_target_file_format, read_only_version_check, target_file_format_version, validate_top_array, HistoryVersion,
};
pub(crate) use self::write::HistoryPart;
use crate::array::{ArrayCell, ArrayParent, DestroyDeepGuard, Place};
use crate::abi::layout as L;
use crate::alloc_slab::{Header, SlabAlloc};
use crate::leaf::short_texts::ShortTexts;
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
    transaction: *const Transaction,
    alloc: Cell<*const SlabAlloc>,
    file_format_version: Cell<i32>,
    /// `m_top`. If it is attached, so are the next two.
    top: ArrayCell,
    /// The refs of the tables. A free slot has the tag for the next key, as a tagged integer.
    tables: ArrayCell,
    table_names: UnsafeCell<ShortTexts>,
    last_seen_mapping_version: Cell<u64>,
    accessors: TableAccessors,
    accessor_mutex: Mutex,
    num_tables: Cell<i32>,
    attached: Cell<bool>,
    is_writable: Cell<bool>,
    schema_change_handler: UnsafeCell<UniqueFunction>,
    tables_to_clear: UnsafeCell<RbTree<u32>>,
}

/// A group is the parent of its tables. Their refs are in `tables`.
impl ArrayParent for Group {
    fn child_ref(&self, ndx: usize) -> usize {
        self.tables.get_ref(ndx)
    }

    fn update_child_ref(&self, ndx: usize, r#ref: usize) {
        self.tables.set(ndx, r#ref as i64) // Throws
    }
}

// ---------------------------------------------------------------------------
// The class
// ---------------------------------------------------------------------------

/// `~Group()`: its accessors are not used again.
impl Drop for Group {
    fn drop(&mut self) {
        if self.top.is_attached() {
            self.detach();
        }
        drop(self.schema_change_handler.get_mut().take());
        self.accessors.free();
    }
}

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
            transaction: transaction,
            alloc: Cell::new(alloc),
            last_seen_mapping_version: Cell::new(0),
            accessors: TableAccessors::new(),
            accessor_mutex: Mutex::new(),
            num_tables: Cell::new(0),
            attached: Cell::new(false),
            is_writable: Cell::new(true),
            schema_change_handler: UnsafeCell::new(UniqueFunction::empty()),
        }
        // SAFETY: same contract. The parent of the arrays is in the same object. C++ leaves the version of
        // the file format as it is, and so does this.
        unsafe {
            let alloc = (*alloc).alloc_ref();
            (&raw mut (*this).top).write(ArrayCell::new(alloc));
            (&raw mut (*this).tables).write(ArrayCell::new(alloc));
            (&raw mut (*this).table_names).write(UnsafeCell::new(ShortTexts::new(alloc, false)));
            (&raw mut (*this).tables_to_clear).write(UnsafeCell::new(RbTree::new()));

            // `init_array_parents()`
            let this = &*this;
            this.table_names().set_parent(this.top.place(L::Group_s_table_name_ndx));
            this.tables.set_parent(this.top.place(L::Group_s_table_refs_ndx));
        }
    }

    /// The place of the ref of the table at an index.
    ///
    /// # Safety
    /// The group must stay in place, and outlive the use of the result.
    pub(crate) unsafe fn place(&self, ndx: usize) -> Place {
        // SAFETY: same contract.
        unsafe { Place::new(NonNull::from(self), ndx) }
    }

    /// The group that is the parent of the top array of a table.
    ///
    /// # Safety
    /// `place` must be `NONE` or from [`Self::place`], and the group must stay alive during `'a`.
    pub(crate) unsafe fn at_place<'a>(place: Place) -> Option<&'a Group> {
        // SAFETY: same contract.
        place.parent().map(|group| unsafe { group.cast::<Group>().as_ref() })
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
        // SAFETY: the array is constructed.
        unsafe { ShortTexts::as_cell(self.table_names.get()) }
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
        self.0.destroy()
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

    /// `init_from_parent()` for `m_table_names` and `m_tables`. The top array must be attached.
    fn attach_children(&self) {
        self.table_names().init_from_parent();
        self.tables.init_from_parent();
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
        let top_guard = DestroyDeepGuard::new(top);
        names.create_empty(L::NodeHeader_wtype_Multiply); // Throws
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
