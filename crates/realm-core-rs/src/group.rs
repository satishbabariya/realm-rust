//! Port of `realm/group.cpp`: `Group`, the root of the nodes of a Realm. It has the names and the refs of
//! the tables, and the accessors of the tables that are in use.
//!
//! group.o is the first member of its archive with a copy of some inline C++ functions and class objects
//! that later members have too. What a link would take from there has to be defined here: the class objects
//! of the memory streams, and those of `Group` and `TableWriter`.
//!
//! The assertions are those of a release build. `verify()` is empty.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod accessors;
mod memory_streams;
mod startup;
mod tables;
mod top;
mod write;

use core::cell::{Cell, UnsafeCell};
use core::mem::offset_of;
use core::ptr::{null, null_mut};

use self::accessors::TableAccessors;
pub(crate) use self::tables::throw_no_such_table;
pub(crate) use self::top::{
    fake_target_file_format, read_only_version_check, target_file_format_version, validate_top_array, HistoryVersion,
};
pub(crate) use self::write::{
    default_table_writer_write_names, default_table_writer_write_tables, DefaultTableWriter, HistoryInfo,
    TI_DEFAULT_TABLE_WRITER,
};
use crate::abi::array::{create_static, vtable_fn, Array, ArrayCell, DestroyDeepGuard};
use crate::abi::layout as L;
use crate::abi::vtable::{address_point, name_bytes, si_class_type_info, Slot};
use crate::alloc_slab::{slab_alloc_d0, Config, Header, SlabAlloc};
use crate::array_string_short::ArrayStringShort;
use crate::compression::InputStream;
use crate::cxx::{operator_delete, with_string, OnDrop, OnUnwind};
use crate::db::ReadLockInfo;
use crate::libstdcxx::{CxxBox, StdString};
use crate::mutex::Mutex;
use crate::rb_tree::RbTree;
use crate::replication::handle::Replication;
use crate::serializer::throw_stale_accessor;
use crate::table::G_DUMMY_REPLICATION;
use crate::transact_log::parser::{has_schema_change, BlockStream, CxxStream};
use crate::unique_function::UniqueFunction;

/// `NodeHeader::type_Normal` and `type_HasRefs`
const TYPE_NORMAL: i32 = 0;
const TYPE_HAS_REFS: i32 = 2;

/// A C++ `Group`. A reference to one is a promise that it is constructed and stays in its place. Other
/// pointers reach it at the same time, so all that changes is in a cell. A `Transaction` starts with one.
#[repr(C)]
pub struct Group {
    vptr: Cell<*const u8>,
    /// The allocator that the group owns, or null.
    local_alloc: Cell<*mut SlabAlloc>,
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
const _: () = {
    assert!(size_of::<Group>() == L::Group_SIZE);
    assert!(offset_of!(Group, local_alloc) == L::Group_m_local_alloc);
    assert!(offset_of!(Group, alloc) == L::Group_m_alloc);
    assert!(offset_of!(Group, file_format_version) == L::Group_m_file_format_version);
    assert!(offset_of!(Group, top) == L::Group_m_top);
    assert!(offset_of!(Group, tables) == L::Group_m_tables);
    assert!(offset_of!(Group, table_names) == L::Group_m_table_names);
    assert!(offset_of!(Group, last_seen_mapping_version) == L::Group_m_last_seen_mapping_version);
    assert!(offset_of!(Group, accessors) == L::Group_m_table_accessors);
    assert!(offset_of!(Group, accessor_mutex) == L::Group_m_accessor_mutex);
    assert!(offset_of!(Group, num_tables) == L::Group_m_num_tables);
    assert!(offset_of!(Group, attached) == L::Group_m_attached);
    assert!(offset_of!(Group, is_writable) == L::Group_m_is_writable);
    assert!(offset_of!(Group, notify_handler) == L::Group_m_notify_handler);
    assert!(offset_of!(Group, schema_change_handler) == L::Group_m_schema_change_handler);
    assert!(offset_of!(Group, tables_to_clear) == L::Group_m_tables_to_clear);
};

// ---------------------------------------------------------------------------
// The class
// ---------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZTIN5realm11ArrayParentE"]
    static TI_ARRAY_PARENT: [u8; 0];
}

#[export_name = "_ZTSN5realm5GroupE"]
pub static TS_GROUP: [u8; 15] = name_bytes("N5realm5GroupE\0");
#[export_name = "_ZTIN5realm5GroupE"]
pub static TI_GROUP: [Slot; 3] = si_class_type_info(&TS_GROUP, (&raw const TI_ARRAY_PARENT).cast());
#[export_name = "_ZTVN5realm5GroupE"]
pub static VTABLE_GROUP: [Slot; 8] = [
    Slot::new(null()),
    Slot::new(TI_GROUP.as_ptr().cast()),
    Slot::new(group_d1 as *const u8),
    Slot::new(group_d0 as *const u8),
    Slot::new(group_get_child_ref as *const u8),
    Slot::new(group_update_child_ref as *const u8),
    Slot::new(group_is_frozen as *const u8),
    Slot::new(group_get_repl as *const u8),
];

impl Group {
    /// `Group(alloc)`: a group that is not attached yet.
    ///
    /// # Safety
    /// `this` must be writable, and the group must stay in place. `alloc` must outlive it.
    pub(crate) unsafe fn construct(this: *mut Self, alloc: *const SlabAlloc) {
        // SAFETY: same contract.
        unsafe { Self::construct_members(this, null_mut(), alloc) }
    }

    /// The initializers of the members.
    ///
    /// # Safety
    /// As for [`construct`](Self::construct). `local_alloc` must be null or a `new SlabAlloc`, which the
    /// group then owns.
    unsafe fn construct_members(this: *mut Self, local_alloc: *mut SlabAlloc, alloc: *const SlabAlloc) {
        macro_rules! init {
            ($($field:ident: $value:expr,)*) => {
                // SAFETY: same contract.
                unsafe { $((&raw mut (*this).$field).write($value);)* }
            };
        }
        init! {
            vptr: Cell::new(address_point(&VTABLE_GROUP)),
            local_alloc: Cell::new(local_alloc),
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

    /// A constructor for a group with its own allocator. `open` attaches both.
    ///
    /// # Safety
    /// `this` must be writable, and the group must stay in place.
    unsafe fn construct_local(this: *mut Self, open: impl FnOnce(&Group)) {
        // SAFETY: same contract. If `open` throws, the members are destroyed.
        unsafe {
            let alloc = CxxBox::construct(|alloc| SlabAlloc::construct(alloc)).into_raw(); // Throws
            Self::construct_members(this, alloc, alloc);
            let on_unwind = OnUnwind::new(this, Self::destroy_members);
            open(&*this); // Throws
            on_unwind.disarm();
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
            let local_alloc = this.local_alloc.get();
            if !local_alloc.is_null() {
                slab_alloc_d0(local_alloc.cast());
            }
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
            // A derived class is destroyed before this.
            group.vptr.set(address_point(&VTABLE_GROUP));
            if group.top.is_attached() {
                group.detach();
                if !group.local_alloc.get().is_null() {
                    group.slab_alloc().detach();
                }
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

    /// `is_frozen()`, which is virtual.
    fn is_frozen(&self) -> bool {
        // SAFETY: the group has a vtable with this function.
        unsafe { vtable_fn::<extern "C" fn(&Group) -> bool>(self.as_ptr(), L::Group_is_frozen_VSLOT)(self) }
    }

    /// `get_repl()`, which is virtual: where the pointer to the replication is.
    fn repl_slot(&self) -> *const *mut u8 {
        type GetRepl = extern "C" fn(&Group) -> *const *mut u8;
        // SAFETY: the group has a vtable with this function.
        unsafe { vtable_fn::<GetRepl>(self.as_ptr(), L::Group_get_repl_VSLOT)(self) }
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

    /// Attaches a group to the file or the buffer that its own allocator has.
    ///
    /// # Safety
    /// As for [`attach`](Self::attach).
    unsafe fn attach_own(&self, top_ref: usize) {
        // SAFETY: same contract.
        unsafe { self.attach(top_ref, true, Missing::Create, usize::MAX, u64::MAX) } // Throws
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

    /// `open(top_ref, file_path)`: the end of the constructors for a file and a buffer.
    ///
    /// # Safety
    /// As for [`attach`](Self::attach). No other node of the allocator may be in use.
    unsafe fn open(&self, top_ref: usize, path: &StdString) {
        let alloc = self.slab_alloc();
        // SAFETY: if this throws, the group is not used.
        let detach = OnDrop::new(|| unsafe { alloc.detach() });
        let version = read_only_version_check(alloc, top_ref, path); // Throws
        self.file_format_version.set(if version == 0 { target_file_format_version(version, 0) } else { version });
        // SAFETY: same contract.
        unsafe {
            alloc.reset_free_space_tracking(); // Throws
            self.attach_own(top_ref); // Throws
        }
        detach.cancel();
    }
}

/// `group`, or null.
pub(crate) fn group_ptr(group: Option<&Group>) -> *mut u8 {
    group.map_or(null_mut(), Group::as_ptr)
}

// ---------------------------------------------------------------------------
// C++ names
// ---------------------------------------------------------------------------

/// `bool Group::is_frozen() const noexcept`
#[export_name = "_ZNK5realm5Group9is_frozenEv"]
pub extern "C" fn group_is_frozen(_this: &Group) -> bool {
    false
}

/// `Replication* const* Group::get_repl() const`
#[export_name = "_ZNK5realm5Group8get_replEv"]
pub extern "C" fn group_get_repl(_this: &Group) -> *const *mut u8 {
    &raw const G_DUMMY_REPLICATION
}

/// `ref_type Group::get_child_ref(size_t child_ndx) const noexcept`
#[export_name = "_ZNK5realm5Group13get_child_refEm"]
pub extern "C" fn group_get_child_ref(this: &Group, ndx: usize) -> usize {
    this.tables.get_ref(ndx)
}

/// `void Group::update_child_ref(size_t child_ndx, ref_type new_ref)`
#[export_name = "_ZN5realm5Group16update_child_refEmm"]
pub extern "C-unwind" fn group_update_child_ref(this: &Group, ndx: usize, r#ref: usize) {
    this.tables.set(ndx, r#ref as i64) // Throws
}

/// `Group::Group(SlabAlloc* alloc) noexcept`
///
/// # Safety
/// As for [`Group::construct`].
#[export_name = "_ZN5realm5GroupC1EPNS_9SlabAllocE"]
pub unsafe extern "C" fn group_c1_slab(this: *mut Group, alloc: *const SlabAlloc) {
    // SAFETY: same contract.
    unsafe { Group::construct(this, alloc) }
}

/// # Safety
/// As for [`group_c1_slab`].
#[export_name = "_ZN5realm5GroupC2EPNS_9SlabAllocE"]
pub unsafe extern "C" fn group_c2_slab(this: *mut Group, alloc: *const SlabAlloc) {
    // SAFETY: same contract.
    unsafe { Group::construct(this, alloc) }
}

/// `Group::Group()`: an empty group in memory.
///
/// # Safety
/// `this` must be writable, and the group must stay in place.
#[export_name = "_ZN5realm5GroupC1Ev"]
pub unsafe extern "C-unwind" fn group_c1(this: *mut Group) {
    let open = |group: &Group| {
        group.slab_alloc().attach_empty(); // Throws
        group.file_format_version.set(target_file_format_version(0, 0));
        // SAFETY: there is no top array.
        unsafe { group.attach_own(0) } // Throws
    };
    // SAFETY: same contract.
    unsafe { Group::construct_local(this, open) } // Throws
}

/// # Safety
/// As for [`group_c1`].
#[export_name = "_ZN5realm5GroupC2Ev"]
pub unsafe extern "C-unwind" fn group_c2(this: *mut Group) {
    // SAFETY: same contract.
    unsafe { group_c1(this) } // Throws
}

/// `explicit Group::Group(const std::string& file_path, const char* encryption_key)`
///
/// # Safety
/// As for [`group_c1`]. The key must be null or have 64 bytes.
#[export_name = "_ZN5realm5GroupC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKc"]
pub unsafe extern "C-unwind" fn group_c1_path(this: *mut Group, path: &StdString, encryption_key: *const u8) {
    let open = |group: &Group| {
        let mut config = Config { encryption_key, read_only: true, no_create: true, ..Config::DEFAULT };
        // SAFETY: same contract. The allocator is new.
        unsafe {
            let top_ref = group.slab_alloc().attach_file(path, &mut config, null_mut()); // Throws
            // Changes are possible, but are not written to the file.
            group.slab_alloc().set_read_only(false);
            group.open(top_ref, path); // Throws
        }
    };
    // SAFETY: same contract.
    unsafe { Group::construct_local(this, open) } // Throws
}

/// # Safety
/// As for [`group_c1_path`].
#[export_name = "_ZN5realm5GroupC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEPKc"]
pub unsafe extern "C-unwind" fn group_c2_path(this: *mut Group, path: &StdString, encryption_key: *const u8) {
    // SAFETY: same contract.
    unsafe { group_c1_path(this, path, encryption_key) } // Throws
}

/// `explicit Group::Group(BinaryData buffer, bool take_ownership)`
///
/// # Safety
/// As for [`group_c1`]. The buffer must be readable while the group exists. If the group is to own it, it
/// must be from `new char[]`.
#[export_name = "_ZN5realm5GroupC1ENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn group_c1_buffer(this: *mut Group, data: *const u8, size: usize, take_ownership: u32) {
    let open = |group: &Group| {
        // SAFETY: same contract. The allocator is new.
        unsafe {
            let top_ref = group.slab_alloc().attach_buffer(data, size); // Throws
            with_string(b"", |path| group.open(top_ref, path)); // Throws
            // GCC leaves the upper bits of narrow argument registers undefined.
            if take_ownership as u8 != 0 {
                group.slab_alloc().own_buffer();
            }
        }
    };
    // SAFETY: same contract.
    unsafe { Group::construct_local(this, open) } // Throws
}

/// # Safety
/// As for [`group_c1_buffer`].
#[export_name = "_ZN5realm5GroupC2ENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn group_c2_buffer(this: *mut Group, data: *const u8, size: usize, take_ownership: u32) {
    // SAFETY: same contract.
    unsafe { group_c1_buffer(this, data, size, take_ownership) } // Throws
}

/// `Group::~Group() noexcept`
///
/// # Safety
/// As for [`Group::destroy`].
#[export_name = "_ZN5realm5GroupD1Ev"]
pub unsafe extern "C" fn group_d1(this: *mut Group) {
    // SAFETY: same contract.
    unsafe { Group::destroy(this) }
}

/// # Safety
/// As for [`group_d1`].
#[export_name = "_ZN5realm5GroupD2Ev"]
pub unsafe extern "C" fn group_d2(this: *mut Group) {
    // SAFETY: same contract.
    unsafe { Group::destroy(this) }
}

/// # Safety
/// As for [`group_d1`], and `this` must be from `new`.
#[export_name = "_ZN5realm5GroupD0Ev"]
pub unsafe extern "C" fn group_d0(this: *mut Group) {
    // SAFETY: same contract.
    unsafe {
        Group::destroy(this);
        operator_delete(this.cast(), size_of::<Group>());
    }
}

/// `int Group::get_file_format_version() const noexcept`
#[export_name = "_ZNK5realm5Group23get_file_format_versionEv"]
pub extern "C" fn get_file_format_version(this: &Group) -> i32 {
    this.file_format_version()
}

/// `void Group::set_file_format_version(int) noexcept`
#[export_name = "_ZN5realm5Group23set_file_format_versionEi"]
pub extern "C" fn set_file_format_version(this: &Group, version: i32) {
    this.set_file_format_version(version)
}

/// `int Group::get_committed_file_format_version() const noexcept`
#[export_name = "_ZNK5realm5Group33get_committed_file_format_versionEv"]
pub extern "C" fn get_committed_file_format_version(this: &Group) -> i32 {
    this.slab_alloc().committed_file_format_version()
}

/// `void Group::verify() const`
#[export_name = "_ZNK5realm5Group6verifyEv"]
pub extern "C" fn group_verify(_this: &Group) {}

/// `void Group::detach() noexcept`
#[export_name = "_ZN5realm5Group6detachEv"]
pub extern "C-unwind" fn group_detach(this: &Group) {
    this.detach() // Throws
}

/// `void Group::attach(ref_type, bool writable, bool create_group_when_missing, size_t file_size,
/// uint_fast64_t version)`
///
/// # Safety
/// As for `Group::attach`.
#[export_name = "_ZN5realm5Group6attachEmbbmm"]
pub unsafe extern "C-unwind" fn group_attach(
    this: &Group,
    top_ref: usize,
    writable: u32,
    create_group_when_missing: u32,
    file_size: usize,
    version: u64,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let missing = if create_group_when_missing as u8 != 0 { Missing::Create } else { Missing::Leave };
    // SAFETY: same contract.
    unsafe { this.attach(top_ref, writable as u8 != 0, missing, file_size, version) } // Throws
}

/// `void Group::attach_shared(ref_type new_top_ref, size_t new_file_size, bool writable, VersionID version)`
///
/// # Safety
/// As for [`Group::attach_shared`].
#[export_name = "_ZN5realm5Group13attach_sharedEmmbNS_9VersionIDE"]
pub unsafe extern "C-unwind" fn attach_shared(
    this: &Group,
    top_ref: usize,
    file_size: usize,
    writable: u32,
    version: u64,
    _reader_idx: u64,
) {
    let lock = ReadLockInfo { version, top_ref: top_ref as u64, file_size: file_size as u64, ..ReadLockInfo::NONE };
    // SAFETY: same contract.
    unsafe { this.attach_shared(&lock, writable as u8 != 0) } // Throws
}

/// `void Group::update_refs(ref_type top_ref) noexcept`
///
/// # Safety
/// As for `Group::update_refs`.
#[export_name = "_ZN5realm5Group11update_refsEm"]
pub unsafe extern "C-unwind" fn update_refs(this: &Group, top_ref: usize) {
    // SAFETY: same contract.
    unsafe { this.update_refs(top_ref) }
}

/// `void Group::remap_and_update_refs(ref_type new_top_ref, size_t new_file_size, bool writable)`
///
/// # Safety
/// As for [`Group::remap_and_update_refs`].
#[export_name = "_ZN5realm5Group21remap_and_update_refsEmmb"]
pub unsafe extern "C-unwind" fn remap_and_update_refs(this: &Group, top_ref: usize, file_size: usize, writable: u32) {
    let lock = ReadLockInfo { top_ref: top_ref as u64, file_size: file_size as u64, ..ReadLockInfo::NONE };
    // SAFETY: same contract.
    unsafe { this.remap_and_update_refs(&lock, writable as u8 != 0) } // Throws
}

/// `void Group::create_empty_group()`
#[export_name = "_ZN5realm5Group18create_empty_groupEv"]
pub extern "C-unwind" fn create_empty_group(this: &Group) {
    this.create_empty_group() // Throws
}

/// `void Group::open(ref_type top_ref, const std::string& file_path)`
///
/// # Safety
/// As for `Group::open`.
#[export_name = "_ZN5realm5Group4openEmRKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn group_open(this: &Group, top_ref: usize, path: &StdString) {
    // SAFETY: same contract.
    unsafe { this.open(top_ref, path) } // Throws
}

/// `void Group::advance_transact(ref_type new_top_ref, util::InputStream*, bool writable)`
///
/// # Safety
/// As for [`Group::advance_transact`]. The stream must be null or valid.
#[export_name = "_ZN5realm5Group16advance_transactEmPNS_4util11InputStreamEb"]
pub unsafe extern "C-unwind" fn advance_transact(this: &Group, top_ref: usize, input: InputStream, writable: u32) {
    let mut stream;
    let input: Option<&mut dyn BlockStream<'_>> = if input.0.is_null() {
        None
    } else {
        // SAFETY: same contract.
        stream = unsafe { CxxStream::new(input) };
        Some(&mut stream)
    };
    // SAFETY: same contract.
    unsafe { this.advance_transact(top_ref as u64, input, writable as u8 != 0) } // Throws
}
