//! `object-store/impl/transact_log_handler.cpp`: the transaction log
//! observers object-store advances, promotes and rolls back with, the KVO
//! adapter that turns their findings into `BindingContext` callbacks, and the
//! `_impl::transaction::*` entry points.
//!
//! Every class here is local to the C++ file (anonymous namespace), so only
//! the heap traffic and the calls out are mirrored: the containers keep
//! libstdc++'s layout and growth, and the observer templates of
//! `Transaction` live in `transaction/observe.rs`.
//!
//! Layouts (x86-64, GCC 13):
//! - `TransactionChangeInfo` (0x58): `vector<CollectionChangeInfo>
//!   collections` 0x0, `unordered_map<TableKey, ObjectChangeSet> tables`
//!   0x18, `bool schema_changed` 0x50.
//! - `CollectionChangeInfo` (0x30): `TableKey` 0x0, `ObjKey` 0x8,
//!   `StablePath` 0x10, `CollectionChangeBuilder*` 0x28.
//! - `BindingContext::ObserverState` (0x50): `TableKey` 0x0, `ObjKey` 0x8,
//!   `void* info` 0x10, `unordered_map<int64_t, ColumnInfo> changes` 0x18.
//! - `BindingContext::ColumnInfo` (0x20): `Kind` 0x0, `IndexSet` 0x8.
//! - `KVOAdapter::ListInfo` (0x100): observer 0x0, builder 0x8, `ColKey` 0xf8.
//!
//! Release build: `REALM_ASSERT` and `REALM_ASSERT_DEBUG` compile to nothing.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::collection_change_builder::{
    builder_default, builder_move_construct, ccb_clean_up_stale_moves, ccb_clear, ccb_erase, ccb_insert, ccb_modify,
    ccb_move, ccs_destroy, ccs_empty, ccs_moves_len, ccs_sets, paths_insert,
};
use super::collection_notifier::{
    notifier_package_after_advance, notifier_package_before_advance, notifier_package_package_and_wait,
    notifier_package_version,
};
use super::hashtable as ht;
use super::index_set::{
    index_set_add, index_set_add_set, index_set_copy_assign, index_set_count, index_set_destroy, index_set_is_empty,
    index_set_remove_set, Ranges, Set as IndexSet,
};
use super::object_changeset as ocs;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::db::{sp_add_ref_lock, sp_release};
use crate::table_ref::{const_table_ref_arrow, const_table_ref_unsafe_create, TableRefRepr};
use crate::transact_log::parser::BlockStream;
use crate::transact_log::StableIndex;
use crate::db::VersionId;
use crate::transaction::observe::{parse_transact_log, InstructionHandler};
use crate::transaction::{Stage, Transaction};
use core::ptr::null_mut;
use crate::object_store::shared_realm::read_group as realm_read_group;
use crate::spec::get_key as spec_get_key;

// ---------------------------------------------------------------------------
// Layouts
// ---------------------------------------------------------------------------

const TCI_COLLECTIONS: usize = 0x0;
const TCI_TABLES: usize = 0x18;
const TCI_SCHEMA_CHANGED: usize = 0x50;
const TCI_SIZE: usize = 0x58;

const CCI_TABLE_KEY: usize = 0x0;
const CCI_OBJ_KEY: usize = 0x8;
const CCI_PATH: usize = 0x10;
const CCI_CHANGES: usize = 0x28;
const CCI_SIZE: usize = 0x30;

const OS_TABLE_KEY: usize = 0x0;
const OS_OBJ_KEY: usize = 0x8;
const OS_INFO: usize = 0x10;
const OS_CHANGES: usize = 0x18;
const OS_SIZE: usize = 0x50;

const LI_OBSERVER: usize = 0x0;
const LI_BUILDER: usize = 0x8;
const LI_COL_KEY: usize = 0xf8;
const LI_SIZE: usize = 0x100;
const _: () = assert!(LI_BUILDER + 0xf0 == LI_COL_KEY);

/// `NotifierPackage`: two `shared_ptr` words, a vector, a pointer.
const NP_SIZE: usize = 0x30;

/// `BindingContext` virtual slots (byte offsets from the vptr).
const BC_WILL_SEND_NOTIFICATIONS: usize = 0x10;
const BC_DID_SEND_NOTIFICATIONS: usize = 0x18;
const BC_GET_OBSERVED_ROWS: usize = 0x30;
const BC_WILL_CHANGE: usize = 0x38;
const BC_DID_CHANGE: usize = 0x40;
/// `std::weak_ptr<Realm> realm`, after the vptr.
const BC_REALM: usize = 0x8;

/// `ColumnInfo::Kind`
const KIND_SET: i32 = 1;
const KIND_INSERT: i32 = 2;
const KIND_REMOVE: i32 = 3;
const KIND_SET_ALL: i32 = 4;

/// `TableKey()`: `null_value`.
const NULL_TABLE_KEY: u32 = u32::MAX >> 1;
/// `ColKey` attribute `col_attr_List` (bit 5 of the attributes at bit 22).
const COL_ATTR_LIST: u64 = 32 << 22;

/// The address of the field at byte offset `off` of `p`. Computing it is
/// safe; dereferencing it needs `p` to point to a live object with that field.
#[inline]
fn f<T>(p: *mut u8, off: usize) -> *mut T {
    p.wrapping_add(off).cast()
}

/// `unordered_map<TableKey, ObjectChangeSet>`: `next`, the 4-byte key, the
/// change set at 0x10, the cached hash at 0xb8.
struct Tables;
const TN_VALUE: usize = 0x10;
impl ht::Kind for Tables {
    const NODE_SIZE: usize = 0xc0;
    const KEY32: bool = true;
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: `n` is a node of this map with a constructed value (`ht::Kind`'s contract).
        unsafe {
            ocs::destroy(n.add(TN_VALUE));
        }
    }
}
/// # Safety
///
/// `n` points to a hash node whose value slot is storage for an `ObjectChangeSet`.
unsafe fn init_change_set(n: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = n.add(TN_VALUE);
        for i in 0..3 {
            ht::init(v.add(i * ht::TABLE_SIZE));
        }
    }
}

/// `unordered_map<int64_t, ColumnInfo>`: `next`, the key, the kind at 0x10,
/// the `IndexSet` at 0x18; no cached hash.
struct Changes;
const CN_KIND: usize = 0x10;
const CN_INDICES: usize = 0x18;
impl ht::Kind for Changes {
    const NODE_SIZE: usize = 0x30;
    const CACHED: bool = false;
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: `n` is a node of this map with a constructed value (`ht::Kind`'s contract).
        unsafe {
            index_set_destroy(n.add(CN_INDICES).cast());
        }
    }
}
/// # Safety
///
/// `n` points to a hash node whose value slot is storage for a `ColumnInfo`.
unsafe fn init_column_info(n: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<i32>(n, CN_KIND) = 0;
        core::ptr::write_bytes(n.add(CN_INDICES), 0, 24);
    }
}

// ---------------------------------------------------------------------------
// libstdc++ vector words
// ---------------------------------------------------------------------------

#[repr(C)]
struct Vec3 {
    b: *mut u8,
    e: *mut u8,
    c: *mut u8,
}
const _: () = assert!(core::mem::size_of::<Vec3>() == 24);
impl Vec3 {
    const fn null() -> Self {
        Vec3 { b: null_mut(), e: null_mut(), c: null_mut() }
    }
    fn len_bytes(&self) -> usize {
        self.e as usize - self.b as usize
    }
    /// The storage, without the elements.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. Its elements are destroyed; the buffer is not used again.
    unsafe fn dealloc(&mut self) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if !self.b.is_null() {
                operator_delete(self.b, self.c as usize - self.b as usize);
            }
        }
    }
    /// `_M_realloc_insert` at the end for an element of `size` bytes:
    /// doubled capacity, the new element built by `build`, the old ones
    /// moved by `relocate(dst, src)` (which also destroys `src`), the old
    /// storage freed. Returns the new element's slot.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. Its elements are `size` bytes, and `relocate` moves one such element (destroying the source).
    unsafe fn grow(
        &mut self,
        size: usize,
        build: impl FnOnce(*mut u8),
        relocate: unsafe fn(*mut u8, *mut u8),
    ) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let len = self.len_bytes() / size;
            let max = isize::MAX as usize / size;
            if len == max {
                crate::query_engine::throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
            }
            let mut cap = len + len.max(1);
            if cap < len || cap > max {
                cap = max;
            }
            let nb = operator_new(cap * size);
            let slot = nb.add(len * size);
            build(slot);
            for i in 0..len {
                relocate(nb.add(i * size), self.b.add(i * size));
            }
            self.dealloc();
            self.b = nb;
            self.e = slot.add(size);
            self.c = nb.add(cap * size);
            slot
        }
    }
    /// `push_back` of a trivially relocatable `size`-byte element.
    ///
    /// # Safety
    ///
    /// `self` is a valid vector: null, or an `operator_new` buffer with `b <= e <= c`. Its elements are `size` bytes, trivially relocatable; `src` points to `size` readable bytes.
    unsafe fn push_pod(&mut self, size: usize, src: *const u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.e != self.c {
                core::ptr::copy_nonoverlapping(src, self.e, size);
                self.e = self.e.add(size);
            } else {
                /// # Safety
                ///
                /// `d` is writable and `s` readable for 8 bytes.
                unsafe fn mv8(d: *mut u8, s: *mut u8) {
                    // SAFETY: the caller guarantees the pointers (see `# Safety`).
                    unsafe {
                        *(d as *mut u64) = *(s as *const u64);
                    }
                }
                /// # Safety
                ///
                /// `d` is writable and `s` readable for 4 bytes.
                unsafe fn mv4(d: *mut u8, s: *mut u8) {
                    // SAFETY: the caller guarantees the pointers (see `# Safety`).
                    unsafe {
                        *(d as *mut u32) = *(s as *const u32);
                    }
                }
                let relocate: unsafe fn(*mut u8, *mut u8) = if size == 8 { mv8 } else { mv4 };
                self.grow(size, |slot| core::ptr::copy_nonoverlapping(src, slot, size), relocate);
            }
        }
    }
}

/// `~vector<ObserverState>()`: each state's `changes`, then the storage.
///
/// # Safety
///
/// `v` points to a valid `vector<ObserverState>`, not used again.
unsafe fn observers_destroy(v: *mut Vec3) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut p = (*v).b;
        while p != (*v).e {
            ht::destroy::<Changes>(p.add(OS_CHANGES));
            p = p.add(OS_SIZE);
        }
        (*v).dealloc();
    }
}

/// `std::vector<ObserverState> observers` filled from
/// `context->get_observed_rows()`, destroyed when dropped (also on unwind).
struct Observers(Vec3);
impl Observers {
    /// # Safety
    ///
    /// `context` is null or points to a live `BindingContext`.
    unsafe fn get(context: *mut u8) -> Self {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut v = Observers(Vec3::null());
            if !context.is_null() {
                let fp: unsafe extern "C-unwind" fn(*mut Vec3, *mut u8) -> *mut Vec3 =
                    core::mem::transmute(vfn(context, BC_GET_OBSERVED_ROWS));
                // `observers = ...`: the returned vector's storage is taken over
                // and the (empty) previous one has none to free.
                fp(&mut v.0, context);
            }
            v
        }
    }
    fn is_empty(&self) -> bool {
        self.0.b == self.0.e
    }
}
impl Drop for Observers {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { observers_destroy(&mut self.0) }
    }
}

/// # Safety
///
/// `obj` points to a live polymorphic object whose vtable has a slot at byte offset `off`.
#[inline]
unsafe fn vfn(obj: *mut u8, off: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(*(obj as *const *const u8)).add(off).cast::<*const u8>()
    }
}

/// # Safety
///
/// `context` points to a live `BindingContext`.
unsafe fn bc_will_send_notifications(context: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let fp: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(context, BC_WILL_SEND_NOTIFICATIONS));
        fp(context)
    }
}
/// # Safety
///
/// `context` points to a live `BindingContext`.
unsafe fn bc_did_send_notifications(context: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let fp: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(context, BC_DID_SEND_NOTIFICATIONS));
        fp(context)
    }
}
/// # Safety
///
/// `context` points to a live `BindingContext`; `observers` and `invalidated` point to valid `vector<ObserverState>`s.
unsafe fn bc_will_change(context: *mut u8, observers: *const Vec3, invalidated: *const Vec3) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let fp: unsafe extern "C-unwind" fn(*mut u8, *const Vec3, *const Vec3) =
            core::mem::transmute(vfn(context, BC_WILL_CHANGE));
        fp(context, observers, invalidated)
    }
}
/// # Safety
///
/// `context` points to a live `BindingContext`; `observers` and `invalidated` point to valid `vector<ObserverState>`s.
unsafe fn bc_did_change(context: *mut u8, observers: *const Vec3, invalidated: *const Vec3, version_changed: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let fp: unsafe extern "C-unwind" fn(*mut u8, *const Vec3, *const Vec3, bool) =
            core::mem::transmute(vfn(context, BC_DID_CHANGE));
        fp(context, observers, invalidated, version_changed)
    }
}

// ---------------------------------------------------------------------------
// UnsupportedSchemaChange
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct Slot(#[allow(dead_code)] *const u8);
const _: () = assert!(core::mem::size_of::<Slot>() == core::mem::size_of::<*const u8>());
// SAFETY: a `Slot` is an immutable vtable or type-info word, never written
// after link time.
unsafe impl Sync for Slot {}

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZNKSt11logic_error4whatEv"]
    fn logic_error_what();
    #[link_name = "_ZNSt11logic_errorD2Ev"]
    fn logic_error_d2(this: *mut u8);
    /// Defined (weak) by every translation unit that catches it.
    #[link_name = "_ZTIN5realm5_impl23UnsupportedSchemaChangeE"]
    static TI_UNSUPPORTED_SCHEMA_CHANGE: u8;
}
extern "C-unwind" {
    #[link_name = "_ZNSt11logic_errorC2EPKc"]
    fn logic_error_c2(this: *mut u8, what: *const u8);
}

/// offset-to-top, typeinfo, D1, D0, `what` (inherited).
#[export_name = "_ZTVN5realm5_impl23UnsupportedSchemaChangeE"]
pub static VTABLE_UNSUPPORTED_SCHEMA_CHANGE: [Slot; 5] = [
    Slot(core::ptr::null()),
    Slot(&raw const TI_UNSUPPORTED_SCHEMA_CHANGE),
    Slot(unsupported_schema_change_d1 as *const u8),
    Slot(unsupported_schema_change_d0 as *const u8),
    Slot(logic_error_what as *const u8),
];

/// `UnsupportedSchemaChange()`
///
/// # Safety
///
/// `this` is storage for an `UnsupportedSchemaChange`.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeC2Ev"]
pub unsafe extern "C-unwind" fn unsupported_schema_change_ctor(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        logic_error_c2(
            this,
            c"Schema mismatch detected: another process has modified the Realm file's schema in an incompatible way"
                .as_ptr()
                .cast(),
        );
        *(this as *mut *const u8) = (&raw const VTABLE_UNSUPPORTED_SCHEMA_CHANGE).cast::<u8>().wrapping_add(16);
    }
}
/// # Safety
///
/// `this` is storage for an `UnsupportedSchemaChange`.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeC1Ev"]
pub unsafe extern "C-unwind" fn unsupported_schema_change_ctor_c1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unsupported_schema_change_ctor(this)
    }
}
/// D2 / D1: reset the vptr, then `~logic_error`.
///
/// # Safety
///
/// `this` points to a constructed `UnsupportedSchemaChange`, not used again.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeD2Ev"]
pub unsafe extern "C" fn unsupported_schema_change_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = (&raw const VTABLE_UNSUPPORTED_SCHEMA_CHANGE).cast::<u8>().wrapping_add(16);
        logic_error_d2(this);
    }
}
/// # Safety
///
/// `this` points to a constructed `UnsupportedSchemaChange`, not used again.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeD1Ev"]
pub unsafe extern "C" fn unsupported_schema_change_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unsupported_schema_change_d2(this)
    }
}
/// D0: D1, then `operator delete(this, 16)`.
///
/// # Safety
///
/// `this` points to a heap `UnsupportedSchemaChange`, not used again.
#[export_name = "_ZN5realm5_impl23UnsupportedSchemaChangeD0Ev"]
pub unsafe extern "C" fn unsupported_schema_change_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        unsupported_schema_change_d1(this);
        operator_delete(this, crate::abi::layout::StdLogicError_SIZE);
    }
}

/// `TransactLogValidationMixin::schema_error()`
#[cold]
#[inline(never)]
fn schema_error() -> ! {
    let pe = PendingException::new(crate::abi::layout::StdLogicError_SIZE);
    // SAFETY: `pe` is fresh storage of the exception's size; the type info
    // and destructor match the class built.
    unsafe {
        unsupported_schema_change_ctor(pe.ptr());
        pe.throw(&raw const TI_UNSUPPORTED_SCHEMA_CHANGE, unsupported_schema_change_d1)
    }
}

// ---------------------------------------------------------------------------
// The handlers
// ---------------------------------------------------------------------------

/// `TransactLogValidator`: every instruction is accepted except removing or
/// renaming tables and columns.
struct Validator;
impl InstructionHandler for Validator {
    unsafe fn select_table(&mut self, _key: u32) {}
    unsafe fn modify_object(&mut self, _col: i64, _key: i64) {}
    unsafe fn create_object(&mut self, _key: i64) {}
    unsafe fn remove_object(&mut self, _key: i64) {}
    unsafe fn collection_set(&mut self, _ndx: usize) {}
    unsafe fn collection_insert(&mut self, _ndx: usize) {}
    unsafe fn collection_move(&mut self, _from: usize, _to: usize) {}
    unsafe fn collection_erase(&mut self, _ndx: usize) {}
    unsafe fn collection_clear(&mut self, _old_size: usize) {}
    unsafe fn select_collection(&mut self, _col: i64, _key: i64, _path: *const u8) {}
    unsafe fn insert_column(&mut self, _col: i64) {}
    unsafe fn erase_column(&mut self, _col: i64) {
        schema_error()
    }
    unsafe fn rename_column(&mut self, _col: i64) {
        schema_error()
    }
    unsafe fn insert_group_level_table(&mut self, _key: u32) {}
    unsafe fn erase_class(&mut self, _key: u32) {
        schema_error()
    }
    unsafe fn rename_class(&mut self, _key: u32) {
        schema_error()
    }
    unsafe fn typed_link_change(&mut self, _col: i64, _dest: u32) {}
    unsafe fn parse_complete(&mut self) {}
}

/// `TransactLogObserver`: records object and collection changes into a
/// `TransactionChangeInfo`.
struct Observer {
    info: *mut u8,
    current_table: u32,
    active_collection: *mut u8,
    active_table: *mut u8,
}
impl Observer {
    fn new(info: *mut u8) -> Self {
        Observer { info, current_table: NULL_TABLE_KEY, active_collection: null_mut(), active_table: null_mut() }
    }
    /// The change info's `collections` vector (dereferencing it needs the
    /// info to be live).
    fn collections(&self) -> *mut Vec3 {
        f(self.info, TCI_COLLECTIONS)
    }
    /// The change info's `tables` map (dereferencing it needs the info to be
    /// live).
    fn tables(&self) -> *mut u8 {
        self.info.wrapping_add(TCI_TABLES)
    }
}

/// `m_info.collections[i] = std::move(m_info.collections.back())`: the keys
/// and pointer are copied; the path's old storage is freed as the vector
/// move-assignment's temporary dies.
///
/// # Safety
///
/// `dst` and `src` point to constructed `CollectionChangeInfo`s; `src`'s path is left empty.
unsafe fn cci_move_assign(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<u32>(dst, CCI_TABLE_KEY) = *f::<u32>(src, CCI_TABLE_KEY);
        *f::<i64>(dst, CCI_OBJ_KEY) = *f::<i64>(src, CCI_OBJ_KEY);
        let mut old = core::ptr::read(f::<Vec3>(dst, CCI_PATH));
        core::ptr::copy_nonoverlapping(src.add(CCI_PATH), dst.add(CCI_PATH), 24);
        core::ptr::write_bytes(src.add(CCI_PATH), 0, 24);
        old.dealloc();
        *f::<*mut u8>(dst, CCI_CHANGES) = *f::<*mut u8>(src, CCI_CHANGES);
    }
}

impl InstructionHandler for Observer {
    unsafe fn select_table(&mut self, key: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.current_table = key;
            let n = ht::find::<Tables>(self.tables(), key as u64);
            self.active_table = if n.is_null() { null_mut() } else { n.add(TN_VALUE) };
        }
    }
    unsafe fn modify_object(&mut self, col: i64, key: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if !self.active_table.is_null() {
                ocs::modifications_add(self.active_table, key as u64, col as u64);
            }
        }
    }
    unsafe fn create_object(&mut self, key: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if !self.active_table.is_null() {
                ocs::insertions_add(self.active_table, key as u64);
            }
        }
    }
    unsafe fn remove_object(&mut self, key: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if self.active_table.is_null() {
                return;
            }
            if !ocs::insertions_remove(self.active_table, key as u64) {
                ocs::deletions_add(self.active_table, key as u64);
            }
            ocs::modifications_remove(self.active_table, key as u64);

            let v = self.collections();
            let mut i = 0usize;
            while i < (*v).len_bytes() / CCI_SIZE {
                let list = (*v).b.add(i * CCI_SIZE);
                if *f::<u32>(list, CCI_TABLE_KEY) != self.current_table {
                    i += 1;
                    continue;
                }
                if *f::<i64>(list, CCI_OBJ_KEY) == key {
                    let n = (*v).len_bytes() / CCI_SIZE;
                    if i + 1 < n {
                        cci_move_assign(list, (*v).b.add((n - 1) * CCI_SIZE));
                    }
                    // pop_back(): the last element's path.
                    (*v).e = (*v).e.sub(CCI_SIZE);
                    (*f::<Vec3>((*v).e, CCI_PATH)).dealloc();
                    // `continue` skips the element moved into slot i (upstream).
                    i += 1;
                    continue;
                }
                i += 1;
            }
        }
    }
    unsafe fn collection_set(&mut self, ndx: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if !self.active_collection.is_null() {
                ccb_modify(self.active_collection, ndx, usize::MAX);
            }
        }
    }
    unsafe fn collection_insert(&mut self, ndx: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if !self.active_collection.is_null() {
                ccb_insert(self.active_collection, ndx, 1, true as u32);
            }
        }
    }
    unsafe fn collection_move(&mut self, from: usize, to: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if !self.active_collection.is_null() {
                ccb_move(self.active_collection, from, to);
            }
        }
    }
    unsafe fn collection_erase(&mut self, ndx: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if !self.active_collection.is_null() {
                ccb_erase(self.active_collection, ndx);
            }
        }
    }
    unsafe fn collection_clear(&mut self, old_size: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            if !self.active_collection.is_null() {
                ccb_clear(self.active_collection, old_size);
            }
        }
    }
    unsafe fn select_collection(&mut self, col: i64, key: i64, path: *const u8) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.modify_object(col, key);
            let table = self.current_table;
            self.active_collection = null_mut();
            let v = self.collections();
            let path_len = (*(path as *const Vec3)).len_bytes() / 8;
            let path_b = (*(path as *const Vec3)).b as *const u64;
            let mut c = (*v).b;
            while c != (*v).e {
                if *f::<u32>(c, CCI_TABLE_KEY) == table
                    && *f::<i64>(c, CCI_OBJ_KEY) == key
                    && crate::collection_parent::stable_path_is_prefix_of(c.add(CCI_PATH), path)
                {
                    let c_len = (*f::<Vec3>(c, CCI_PATH)).len_bytes() / 8;
                    let changes = *f::<*mut u8>(c, CCI_CHANGES);
                    if c_len != path_len {
                        paths_insert(changes, *path_b.add(c_len));
                    } else if self.active_collection.is_null() {
                        // With several exact matches the first is used and the
                        // data propagated to the others later.
                        self.active_collection = changes;
                    }
                }
                c = c.add(CCI_SIZE);
            }
        }
    }
    unsafe fn insert_column(&mut self, _col: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            *f::<bool>(self.info, TCI_SCHEMA_CHANGED) = true;
        }
    }
    unsafe fn erase_column(&mut self, _col: i64) {
        schema_error()
    }
    unsafe fn rename_column(&mut self, _col: i64) {
        schema_error()
    }
    unsafe fn insert_group_level_table(&mut self, _key: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            *f::<bool>(self.info, TCI_SCHEMA_CHANGED) = true;
        }
    }
    unsafe fn erase_class(&mut self, _key: u32) {
        schema_error()
    }
    unsafe fn rename_class(&mut self, _key: u32) {
        schema_error()
    }
    unsafe fn typed_link_change(&mut self, _col: i64, _dest: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            *f::<bool>(self.info, TCI_SCHEMA_CHANGED) = true;
        }
    }
    unsafe fn parse_complete(&mut self) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            let v = self.collections();
            let mut c = (*v).b;
            while c != (*v).e {
                ccb_clean_up_stale_moves(*f::<*mut u8>(c, CCI_CHANGES));
                c = c.add(CCI_SIZE);
            }
            let t = self.tables();
            let mut n = ht::begin(t);
            while !n.is_null() {
                if ocs::empty(n.add(TN_VALUE)) {
                    n = ht::erase_node::<Tables>(t, n);
                } else {
                    n = ht::next(n);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// KVOAdapter
// ---------------------------------------------------------------------------

/// `KVOAdapter : TransactionChangeInfo`. Built in place and never moved: the
/// change info's map and the builders point into themselves.
#[repr(C)]
struct KvoAdapter {
    tci: [u64; TCI_SIZE / 8],
    context: *mut u8,
    observers: *mut Vec3,
    invalidated: Vec3,
    lists: Vec3,
    version: (u64, u64),
    rollback: bool,
}

/// `std::vector<ListInfo>` relocation: the builder is move-constructed and
/// the source destroyed.
///
/// # Safety
///
/// `dst` is storage for a `ListInfo`; `src` points to a constructed one, destroyed here.
unsafe fn list_info_relocate(dst: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(dst, LI_OBSERVER) = *f::<*mut u8>(src, LI_OBSERVER);
        builder_move_construct(dst.add(LI_BUILDER), src.add(LI_BUILDER));
        *f::<i64>(dst, LI_COL_KEY) = *f::<i64>(src, LI_COL_KEY);
        ccs_destroy(src.add(LI_BUILDER));
    }
}

/// `~vector<CollectionChangeInfo>()`: each path, then the storage.
///
/// # Safety
///
/// `v` points to a valid `vector<CollectionChangeInfo>`, not used again.
unsafe fn collections_destroy(v: *mut Vec3) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut c = (*v).b;
        while c != (*v).e {
            (*f::<Vec3>(c, CCI_PATH)).dealloc();
            c = c.add(CCI_SIZE);
        }
        (*v).dealloc();
    }
}

/// `TransactionChangeInfo{}` in place (for the coordinator's locals).
///
/// # Safety
///
/// `info` is storage for a `TransactionChangeInfo`.
pub(super) unsafe fn tci_init(info: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(info, 0, TCI_SIZE);
        ht::init(info.add(TCI_TABLES));
    }
}
/// `~TransactionChangeInfo()`: the tables, then the collections.
///
/// # Safety
///
/// `info` points to a constructed `TransactionChangeInfo`, not used again.
pub(super) unsafe fn tci_destroy(info: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ht::destroy::<Tables>(info.add(TCI_TABLES));
        collections_destroy(f(info, TCI_COLLECTIONS));
    }
}
pub(super) const TCI_BYTES: usize = TCI_SIZE;
pub(super) const CCI_BYTES: usize = CCI_SIZE;
pub(super) const CCI_TABLE: usize = CCI_TABLE_KEY;
pub(super) const CCI_OBJ: usize = CCI_OBJ_KEY;
pub(super) const CCI_STABLE_PATH: usize = CCI_PATH;
pub(super) const CCI_BUILDER: usize = CCI_CHANGES;

impl KvoAdapter {
    fn info(&mut self) -> *mut u8 {
        self.tci.as_mut_ptr().cast()
    }

    /// `KVOAdapter(observers, context, is_rollback)`
    ///
    /// # Safety
    ///
    /// `this`/`self` is storage for the object built, which is not moved afterwards; `observers` points to a valid `vector<ObserverState>`; `context` is null or a live `BindingContext`; `notifiers` and `sg`, where taken, point to a live `NotifierPackage` and `Transaction`.
    unsafe fn init(this: *mut KvoAdapter, observers: *mut Vec3, context: *mut u8, rollback: bool) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            // : TransactionChangeInfo{}
            core::ptr::write_bytes(this as *mut u8, 0, core::mem::size_of::<KvoAdapter>());
            let info = (*this).info();
            ht::init(info.add(TCI_TABLES));
            (*this).context = context;
            (*this).observers = observers;
            (*this).version = (u64::MAX, 0);
            (*this).rollback = rollback;
            if (*observers).b == (*observers).e {
                return;
            }
            // Destroy what was built if a step below throws.
            struct Unwind(*mut KvoAdapter);
            impl Drop for Unwind {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { KvoAdapter::destroy(self.0) }
                }
            }
            let guard = Unwind(this);

            let n_obs = ((*observers).e as usize - (*observers).b as usize) / OS_SIZE;
            let obs = |i: usize| (*observers).b.add(i * OS_SIZE);

            struct TablesNeeded(Vec3);
            impl Drop for TablesNeeded {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { self.0.dealloc() }
                }
            }
            let mut tables_needed = TablesNeeded(Vec3::null());
            for i in 0..n_obs {
                tables_needed.0.push_pod(4, obs(i).add(OS_TABLE_KEY));
            }
            let keys = core::slice::from_raw_parts_mut(tables_needed.0.b as *mut u32, tables_needed.0.len_bytes() / 4);
            keys.sort_unstable();
            let mut unique = 0usize;
            for i in 0..keys.len() {
                if unique == 0 || keys[unique - 1] != keys[i] {
                    keys[unique] = keys[i];
                    unique += 1;
                }
            }
            tables_needed.0.e = tables_needed.0.b.add(unique * 4);

            // auto realm = context->realm.lock();
            struct Realm(*mut u8, *mut u8);
            impl Drop for Realm {
                fn drop(&mut self) {
                    if !self.1.is_null() {
                        // SAFETY: the guard is armed only while it owns what it releases.
                        unsafe { sp_release(self.1) }
                    }
                }
            }
            let wp = context.add(BC_REALM);
            let ctrl = *f::<*mut u8>(wp, 8);
            let realm = if !ctrl.is_null() && sp_add_ref_lock(ctrl) {
                Realm(*f::<*mut u8>(wp, 0), ctrl)
            } else {
                Realm(null_mut(), null_mut())
            };
            let group = realm_read_group(realm.0);
            for i in 0..n_obs {
                let o = obs(i);
                let table = crate::transaction::group_get_table(group, *f::<u32>(o, OS_TABLE_KEY));
                let table: *const TableRefRepr = (&raw const table).cast();
                let keys = const_table_ref_unsafe_create(const_table_ref_arrow(table));
                let keys: *const TableRefRepr = &keys;
                let end = column_count(const_table_ref_arrow(keys));
                for pos in 0..end {
                    let key = if pos < column_count(const_table_ref_arrow(keys)) {
                        spec_get_key(crate::spec::spec_of(const_table_ref_arrow(keys)), pos)
                    } else {
                        // ColKey()
                        i64::MAX
                    };
                    if key as u64 & COL_ATTR_LIST != 0 {
                        (*this).push_list(o, key);
                    }
                }
            }

            // tables.reserve(tables_needed.size()); tables[tbl] = {};
            let tables = info.add(TCI_TABLES);
            ht::reserve::<Tables>(tables, unique);
            for i in 0..unique {
                // The value is already empty; assigning an empty one changes nothing.
                ht::map_index::<Tables>(tables, *(tables_needed.0.b as *const u32).add(i) as u64, init_change_set);
            }
            let lists = &(*this).lists;
            let mut l = lists.b;
            while l != lists.e {
                let o = *f::<*mut u8>(l, LI_OBSERVER);
                // StablePath{{StableIndex(list.col_key, 0)}}
                let path = operator_new(8);
                path.cast::<StableIndex>().write(StableIndex::column(*f::<i64>(l, LI_COL_KEY), 0));
                let mut tmp = [0u64; CCI_SIZE / 8];
                let t: *mut u8 = tmp.as_mut_ptr().cast();
                *f::<u32>(t, CCI_TABLE_KEY) = *f::<u32>(o, OS_TABLE_KEY);
                *f::<i64>(t, CCI_OBJ_KEY) = *f::<i64>(o, OS_OBJ_KEY);
                *f::<Vec3>(t, CCI_PATH) = Vec3 { b: path, e: path.add(8), c: path.add(8) };
                *f::<*mut u8>(t, CCI_CHANGES) = l.add(LI_BUILDER);
                struct Temp(*mut u8);
                impl Drop for Temp {
                    fn drop(&mut self) {
                        // SAFETY: the guard is armed only while it owns what it releases.
                        unsafe { (*f::<Vec3>(self.0, CCI_PATH)).dealloc() }
                    }
                }
                let temp = Temp(t);
                let v: *mut Vec3 = f(info, TCI_COLLECTIONS);
                if (*v).e != (*v).c {
                    core::ptr::copy_nonoverlapping(t, (*v).e, CCI_SIZE);
                    (*v).e = (*v).e.add(CCI_SIZE);
                } else {
                    /// # Safety
                    ///
                    /// `d` is storage for a `ListInfo`; `s` points to a constructed one, destroyed here.
                    unsafe fn mv(d: *mut u8, s: *mut u8) {
                        // SAFETY: the caller guarantees the pointers (see `# Safety`).
                        unsafe {
                            core::ptr::copy_nonoverlapping(s, d, CCI_SIZE);
                        }
                    }
                    (*v).grow(CCI_SIZE, |slot| core::ptr::copy_nonoverlapping(t, slot, CCI_SIZE), mv);
                }
                // The temporary's path was moved from.
                *f::<Vec3>(t, CCI_PATH) = Vec3::null();
                drop(temp);
                l = l.add(LI_SIZE);
            }
            drop(realm);
            drop(tables_needed);
            core::mem::forget(guard);
        }
    }

    /// `m_lists.push_back({&observer, {}, {key}})`
    ///
    /// # Safety
    ///
    /// `self` is initialized; `observer` points to an element of its observers vector.
    unsafe fn push_list(&mut self, observer: *mut u8, key: i64) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let mut tmp = [0u64; LI_SIZE / 8];
            let t: *mut u8 = tmp.as_mut_ptr().cast();
            *f::<*mut u8>(t, LI_OBSERVER) = observer;
            builder_default(t.add(LI_BUILDER));
            *f::<i64>(t, LI_COL_KEY) = key;
            struct Temp(*mut u8);
            impl Drop for Temp {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { ccs_destroy(self.0.add(LI_BUILDER)) }
                }
            }
            let temp = Temp(t);
            let v = &mut self.lists;
            if v.e != v.c {
                let slot = v.e;
                *f::<*mut u8>(slot, LI_OBSERVER) = observer;
                builder_move_construct(slot.add(LI_BUILDER), t.add(LI_BUILDER));
                *f::<i64>(slot, LI_COL_KEY) = key;
                v.e = v.e.add(LI_SIZE);
            } else {
                v.grow(
                    LI_SIZE,
                    |slot| {
                        *f::<*mut u8>(slot, LI_OBSERVER) = observer;
                        builder_move_construct(slot.add(LI_BUILDER), t.add(LI_BUILDER));
                        *f::<i64>(slot, LI_COL_KEY) = key;
                    },
                    list_info_relocate,
                );
            }
            drop(temp);
        }
    }

    /// `~KVOAdapter()`: the lists, the invalidated infos, then the change
    /// info's tables and collections.
    ///
    /// # Safety
    ///
    /// `this` points to an initialized `KvoAdapter`, not used again.
    unsafe fn destroy(this: *mut KvoAdapter) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let lists = &mut (*this).lists;
            let mut l = lists.b;
            while l != lists.e {
                ccs_destroy(l.add(LI_BUILDER));
                l = l.add(LI_SIZE);
            }
            lists.dealloc();
            (*this).invalidated.dealloc();
            let info = (*this).info();
            ht::destroy::<Tables>(info.add(TCI_TABLES));
            collections_destroy(f(info, TCI_COLLECTIONS));
        }
    }

    /// `void before(Transaction& sg)`
    ///
    /// # Safety
    ///
    /// `self` is initialized; `sg` points to a live `Transaction`.
    unsafe fn before(&mut self, sg: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.context.is_null() {
                return;
            }
            let VersionId { version, index } = Transaction::from_ptr(sg).version_id();
            self.version = (version, index);
            let info = self.info();
            let tables = info.add(TCI_TABLES);
            if ht::len(tables) == 0 {
                return;
            }

            let observers = self.observers;
            let mut o = (*observers).b;
            while o != (*observers).e {
                let n = ht::find::<Tables>(tables, *f::<u32>(o, OS_TABLE_KEY) as u64);
                if !n.is_null() {
                    let table = n.add(TN_VALUE);
                    let key = *f::<u64>(o, OS_OBJ_KEY);
                    let gone =
                        if self.rollback { ocs::insertions_contains(table, key) } else { ocs::deletions_contains(table, key) };
                    if gone {
                        self.invalidated.push_pod(8, o.add(OS_INFO));
                    } else {
                        let cols = ocs::get_columns_modified(table, key);
                        if !cols.is_null() {
                            let mut c = ht::begin(cols);
                            while !c.is_null() {
                                let ci = ht::map_index::<Changes>(o.add(OS_CHANGES), ht::key(c), init_column_info);
                                *f::<i32>(ci, CN_KIND) = KIND_SET;
                                c = ht::next(c);
                            }
                        }
                    }
                }
                o = o.add(OS_SIZE);
            }

            let mut l = self.lists.b;
            while l != self.lists.e {
                self.list_before(l);
                l = l.add(LI_SIZE);
            }
            bc_will_change(self.context, observers, &self.invalidated);
        }
    }

    /// The body of `for (auto& list : m_lists)` in `before()`.
    ///
    /// # Safety
    ///
    /// `self` is initialized; `l` points to one of its `ListInfo`s.
    unsafe fn list_before(&mut self, l: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let observer = *f::<*mut u8>(l, LI_OBSERVER);
            let builder = l.add(LI_BUILDER);
            let col = *f::<i64>(l, LI_COL_KEY) as u64;
            let changes_map = observer.add(OS_CHANGES);
            if ccs_empty(builder) {
                // The column may have been marked as modified pre-emptively when
                // the list was selected but the changes ended up a no-op.
                ht::erase_key::<Changes>(changes_map, col);
                return;
            }
            // If the containing row was deleted then changes will be empty.
            if ht::len(changes_map) == 0 {
                return;
            }
            // Otherwise the column was marked as modified.
            let it = ht::find::<Changes>(changes_map, col);
            let kind: *mut i32 = f(it, CN_KIND);
            let indices: *mut IndexSet = f(it, CN_INDICES);
            let (dels, ins, mods) = ccs_sets(builder);

            index_set_remove_set(mods, ins);

            let n_moves = ccs_moves_len(builder);
            if n_moves != 0
                && index_set_count(ins, 0, usize::MAX) == n_moves
                && index_set_count(dels, 0, usize::MAX) == n_moves
            {
                // KVO can't express moves: they become sets on every index the
                // moves actually shifted.
                *kind = KIND_SET;
                index_set_copy_assign(indices, mods);
                index_set_add_set(indices, dels);

                /// # Safety
                ///
                /// `it` iterates a live `IndexSet`.
                unsafe fn in_range(it: &mut Ranges, i: usize) -> bool {
                    // SAFETY: the caller guarantees the pointers (see `# Safety`).
                    unsafe {
                        if !it.at_end() && i >= it.second() {
                            it.inc();
                        }
                        !it.at_end() && i >= it.first() && i < it.second()
                    }
                }
                let mut del_it = Ranges::begin(dels);
                let mut ins_it = Ranges::begin(ins);
                let start = ins_it.first().min(del_it.first());
                let end = Ranges::last_second(ins).max(Ranges::last_second(dels));
                let mut shift: isize = 0;
                for i in start..end {
                    if in_range(&mut del_it, i) {
                        shift -= 1;
                    } else if in_range(&mut ins_it, i.wrapping_add_signed(shift)) {
                        shift += 1;
                    }
                    if shift != 0 {
                        index_set_add(indices, i);
                    }
                }
            }
            // KVO can't express multiple kinds of change at once.
            else if (index_set_is_empty(ins) as u32 + index_set_is_empty(mods) as u32 + index_set_is_empty(dels) as u32)
                < 2
            {
                *kind = KIND_SET_ALL;
            } else if !index_set_is_empty(ins) {
                *kind = KIND_INSERT;
                index_set_copy_assign(indices, ins);
            } else if !index_set_is_empty(mods) {
                *kind = KIND_SET;
                index_set_copy_assign(indices, mods);
            } else {
                *kind = KIND_REMOVE;
                index_set_copy_assign(indices, dels);
            }

            // Rolling back swaps insertions and deletions.
            if self.rollback {
                match *kind {
                    KIND_INSERT => *kind = KIND_REMOVE,
                    KIND_REMOVE => *kind = KIND_INSERT,
                    _ => {}
                }
            }
        }
    }

    /// `void after(Transaction& sg)`
    ///
    /// # Safety
    ///
    /// `self` is initialized; `sg` points to a live `Transaction`.
    unsafe fn after(&mut self, sg: *mut u8) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if self.context.is_null() {
                return;
            }
            let changed = self.version.0 != u64::MAX && self.version.0 != Transaction::from_ptr(sg).version();
            bc_did_change(self.context, self.observers, &self.invalidated, changed);
        }
    }
}

/// # Safety
///
/// `t` points to a live `Table`.
#[inline]
unsafe fn column_count(t: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::abi::layout as L;
        *(t.add(L::Table_m_spec + L::Spec_m_num_public_columns) as *const usize)
    }
}

// ---------------------------------------------------------------------------
// KVOTransactLogObserver
// ---------------------------------------------------------------------------

/// `KVOTransactLogObserver : TransactLogObserver` with its `KVOAdapter`;
/// built in place and never moved.
struct KvoObserver {
    observer: Observer,
    adapter: KvoAdapter,
    notifiers: *mut u8,
    sg: *mut u8,
}
impl KvoObserver {
    /// # Safety
    ///
    /// `this`/`self` is storage for the object built, which is not moved afterwards; `observers` points to a valid `vector<ObserverState>`; `context` is null or a live `BindingContext`; `notifiers` and `sg`, where taken, point to a live `NotifierPackage` and `Transaction`.
    unsafe fn init(
        this: *mut KvoObserver,
        observers: *mut Vec3,
        context: *mut u8,
        notifiers: *mut u8,
        sg: *mut u8,
        rollback: bool,
    ) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            // TransactLogObserver(m_adapter) binds the reference before the
            // adapter is built.
            (&raw mut (*this).observer).write(Observer::new((&raw mut (*this).adapter).cast()));
            KvoAdapter::init(&raw mut (*this).adapter, observers, context, rollback);
            (&raw mut (*this).notifiers).write(notifiers);
            (&raw mut (*this).sg).write(sg);
        }
    }
}
impl InstructionHandler for KvoObserver {
    unsafe fn select_table(&mut self, key: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.select_table(key)
        }
    }
    unsafe fn modify_object(&mut self, col: i64, key: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.modify_object(col, key)
        }
    }
    unsafe fn create_object(&mut self, key: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.create_object(key)
        }
    }
    unsafe fn remove_object(&mut self, key: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.remove_object(key)
        }
    }
    unsafe fn collection_set(&mut self, ndx: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.collection_set(ndx)
        }
    }
    unsafe fn collection_insert(&mut self, ndx: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.collection_insert(ndx)
        }
    }
    unsafe fn collection_move(&mut self, from: usize, to: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.collection_move(from, to)
        }
    }
    unsafe fn collection_erase(&mut self, ndx: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.collection_erase(ndx)
        }
    }
    unsafe fn collection_clear(&mut self, old_size: usize) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.collection_clear(old_size)
        }
    }
    unsafe fn select_collection(&mut self, col: i64, key: i64, path: *const u8) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.select_collection(col, key, path)
        }
    }
    unsafe fn insert_column(&mut self, col: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.insert_column(col)
        }
    }
    unsafe fn erase_column(&mut self, col: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.erase_column(col)
        }
    }
    unsafe fn rename_column(&mut self, col: i64) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.rename_column(col)
        }
    }
    unsafe fn insert_group_level_table(&mut self, key: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.insert_group_level_table(key)
        }
    }
    unsafe fn erase_class(&mut self, key: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.erase_class(key)
        }
    }
    unsafe fn rename_class(&mut self, key: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.rename_class(key)
        }
    }
    unsafe fn typed_link_change(&mut self, col: i64, dest: u32) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.typed_link_change(col, dest)
        }
    }
    unsafe fn parse_complete(&mut self) {
        // SAFETY: the parsed transaction and every structure the observer points to are live (`InstructionHandler`'s contract).
        unsafe {
            self.observer.parse_complete();
            self.adapter.before(self.sg);
            notifier_package_package_and_wait(self.notifiers, Transaction::from_ptr(self.sg).version_of_latest_snapshot());
            notifier_package_before_advance(self.notifiers);
        }
    }
}

/// A `KVOTransactLogObserver` local, built in place by `init`:
/// `~KVOTransactLogObserver()` calls `m_adapter.after(m_sg)`, then the
/// adapter is destroyed (also on unwind). Nothing runs if `init` threw.
struct KvoScope {
    o: core::mem::MaybeUninit<KvoObserver>,
    live: bool,
}
impl KvoScope {
    fn new() -> Self {
        KvoScope { o: core::mem::MaybeUninit::uninit(), live: false }
    }
    /// # Safety
    ///
    /// `this`/`self` is storage for the object built, which is not moved afterwards; `observers` points to a valid `vector<ObserverState>`; `context` is null or a live `BindingContext`; `notifiers` and `sg`, where taken, point to a live `NotifierPackage` and `Transaction`.
    unsafe fn init(&mut self, observers: *mut Vec3, context: *mut u8, notifiers: *mut u8, sg: *mut u8, rollback: bool) {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            KvoObserver::init(self.o.as_mut_ptr(), observers, context, notifiers, sg, rollback);
            self.live = true;
        }
    }
    fn get(&mut self) -> &mut KvoObserver {
        assert!(self.live, "KvoScope::get before init");
        // SAFETY: `live` means `init` built the observer in place.
        unsafe { &mut *self.o.as_mut_ptr() }
    }
}
impl Drop for KvoScope {
    fn drop(&mut self) {
        if !self.live {
            return;
        }
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe {
            let o = self.o.as_mut_ptr();
            struct DestroyAdapter(*mut KvoAdapter);
            impl Drop for DestroyAdapter {
                fn drop(&mut self) {
                    // SAFETY: the guard is armed only while it owns what it releases.
                    unsafe { KvoAdapter::destroy(self.0) }
                }
            }
            let d = DestroyAdapter(&raw mut (*o).adapter);
            (*o).adapter.after((*o).sg);
            drop(d);
        }
    }
}

/// `notifiers.version()`: engaged, and the version.
///
/// # Safety
///
/// `notifiers` points to a live `NotifierPackage`.
unsafe fn package_version(notifiers: *const u8) -> Option<(u64, u64)> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut ret = [0u64; 3];
        notifier_package_version(ret.as_mut_ptr().cast(), notifiers);
        if ret[2] as u8 != 0 {
            Some((ret[0], ret[1]))
        } else {
            None
        }
    }
}

/// `explicit operator bool()`: `!m_notifiers.empty()`.
///
/// # Safety
///
/// `notifiers` points to a live `NotifierPackage`.
unsafe fn package_nonempty(notifiers: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = notifiers.add(0x10) as *const Vec3;
        (*v).b != (*v).e
    }
}

/// The `func` passed to `advance_with_notifications`.
#[derive(Clone, Copy)]
enum Step {
    /// `tr->advance_read(observer, notifiers.version().value_or(VersionID{}))`
    Advance,
    /// `tr->promote_to_write(observer)`
    Begin,
}
/// # Safety
///
/// `sg` points to a live `Transaction`; `notifiers` points to a live `NotifierPackage`.
unsafe fn run_step<H: InstructionHandler>(step: Step, sg: *mut u8, notifiers: *const u8, handler: &mut H) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut parse = |input: &mut dyn BlockStream<'_>| parse_transact_log(input, handler);
        match step {
            Step::Advance => {
                let version = package_version(notifiers)
                    .map_or(VersionId::LATEST, |(version, index)| VersionId { version, index });
                Transaction::from_ptr(sg).advance_read(Some(&mut parse), version);
            }
            Step::Begin => {
                Transaction::from_ptr(sg).promote_to_write(Some(&mut parse));
            }
        }
    }
}

/// `advance_with_notifications(context, sg, func, notifiers)`
///
/// # Safety
///
/// `context` is null or a live `BindingContext`; `sg_ptr` points to a live `shared_ptr<Transaction>`; `notifiers` points to a live `NotifierPackage`.
unsafe fn advance_with_notifications(context: *mut u8, sg_ptr: *const [usize; 2], step: Step, notifiers: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let sg = (*sg_ptr)[0] as *mut u8;
        let old_version = Transaction::from_ptr(sg).version();
        let mut observers = Observers::get(context);

        // Advancing to the latest version with notifiers needs the full observer
        // so there is a point where the target version is known before advancing.
        if observers.is_empty() && (!package_nonempty(notifiers) || package_version(notifiers).is_some()) {
            notifier_package_before_advance(notifiers);
            let mut validator = Validator;
            run_step(step, sg, notifiers, &mut validator);
            let new_version = Transaction::from_ptr(sg).version();
            if !context.is_null() && old_version != new_version {
                let empty = [Vec3::null(), Vec3::null()];
                bc_did_change(context, &empty[0], &empty[1], true);
            }
            // Each call back to the user could close the Realm.
            if Transaction::from_ptr(sg).stage() == Stage::Ready {
                return;
            }
            if !context.is_null() {
                bc_will_send_notifications(context);
            }
            if Transaction::from_ptr(sg).stage() == Stage::Ready {
                return;
            }
            notifier_package_after_advance(notifiers);
            if Transaction::from_ptr(sg).stage() == Stage::Ready {
                return;
            }
            if !context.is_null() {
                bc_did_send_notifications(context);
            }
            return;
        }

        if !context.is_null() {
            bc_will_send_notifications(context);
        }
        {
            let mut scope = KvoScope::new();
            scope.init(&mut observers.0, context, notifiers, sg, false);
            run_step(step, sg, notifiers, scope.get());
        }
        // A no-op if parse_complete() was called.
        notifier_package_package_and_wait(notifiers, Transaction::from_ptr(sg).version());
        notifier_package_after_advance(notifiers);
        if !context.is_null() {
            bc_did_send_notifications(context);
        }
    }
}

// ---------------------------------------------------------------------------
// _impl::transaction
// ---------------------------------------------------------------------------

/// `void advance(Transaction& tr, BindingContext*, VersionID version)`
///
/// # Safety
///
/// `tr` points to a live `Transaction`.
#[export_name = "_ZN5realm5_impl11transaction7advanceERNS_11TransactionEPNS_14BindingContextENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn advance_validated(tr: *mut u8, _context: *mut u8, version: u64, index: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut validator = Validator;
        let mut parse = |input: &mut dyn BlockStream<'_>| parse_transact_log(input, &mut validator);
        Transaction::from_ptr(tr).advance_read(Some(&mut parse), VersionId { version, index });
    }
}

/// `void advance(const std::shared_ptr<Transaction>&, BindingContext*, NotifierPackage&&)`
///
/// # Safety
///
/// `tr` points to a live `shared_ptr<Transaction>`; `context` is null or a live `BindingContext`; `notifiers` points to a live `NotifierPackage`.
#[export_name = "_ZN5realm5_impl11transaction7advanceERKSt10shared_ptrINS_11TransactionEEPNS_14BindingContextEONS0_15NotifierPackageE"]
pub unsafe extern "C-unwind" fn advance_notifying(tr: *const [usize; 2], context: *mut u8, notifiers: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        advance_with_notifications(context, tr, Step::Advance, notifiers)
    }
}

/// `void begin(const std::shared_ptr<Transaction>&, BindingContext*, NotifierPackage&&)`
///
/// # Safety
///
/// `tr` points to a live `shared_ptr<Transaction>`; `context` is null or a live `BindingContext`; `notifiers` points to a live `NotifierPackage`.
#[export_name = "_ZN5realm5_impl11transaction5beginERKSt10shared_ptrINS_11TransactionEEPNS_14BindingContextEONS0_15NotifierPackageE"]
pub unsafe extern "C-unwind" fn begin(tr: *const [usize; 2], context: *mut u8, notifiers: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        advance_with_notifications(context, tr, Step::Begin, notifiers)
    }
}

/// `void cancel(Transaction& tr, BindingContext* context)`
///
/// # Safety
///
/// `tr` points to a live `Transaction` in a write; `context` is null or a live `BindingContext`.
#[export_name = "_ZN5realm5_impl11transaction6cancelERNS_11TransactionEPNS_14BindingContextE"]
pub unsafe extern "C-unwind" fn cancel(tr: *mut u8, context: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut observers = Observers::get(context);
        if observers.is_empty() {
            Transaction::from_ptr(tr).rollback_and_continue_as_read();
            return;
        }
        // A default NotifierPackage owns nothing.
        let mut notifiers = [0u64; NP_SIZE / 8];
        let np: *mut u8 = notifiers.as_mut_ptr().cast();
        let mut scope = KvoScope::new();
        scope.init(&mut observers.0, context, np, tr, true);
        let o = scope.get();
        let mut parse = |input: &mut dyn BlockStream<'_>| parse_transact_log(input, &mut *o);
        Transaction::from_ptr(tr).rollback_and_continue_as_read_observed(&mut parse);
        drop(scope);
    }
}

/// `void advance(Transaction&, TransactionChangeInfo&, VersionID)`
///
/// # Safety
///
/// `tr` points to a live `Transaction`; `info` points to a live `TransactionChangeInfo`.
#[export_name = "_ZN5realm5_impl11transaction7advanceERNS_11TransactionERNS0_21TransactionChangeInfoENS_9VersionIDE"]
pub unsafe extern "C-unwind" fn advance_observed(tr: *mut u8, info: *mut u8, version: u64, index: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if ht::len(info.add(TCI_TABLES)) == 0 && (*f::<Vec3>(info, TCI_COLLECTIONS)).len_bytes() == 0 {
            Transaction::from_ptr(tr).advance_read(None, VersionId { version, index });
        } else {
            let mut o = Observer::new(info);
            let mut parse = |input: &mut dyn BlockStream<'_>| parse_transact_log(input, &mut o);
            Transaction::from_ptr(tr).advance_read(Some(&mut parse), VersionId { version, index });
        }
    }
}

/// `void parse(Transaction&, TransactionChangeInfo&, version_type initial_version, version_type end_version)`
///
/// # Safety
///
/// `tr` points to a live `Transaction`; `info` points to a live `TransactionChangeInfo`.
#[export_name = "_ZN5realm5_impl11transaction5parseERNS_11TransactionERNS0_21TransactionChangeInfoEmm"]
pub unsafe extern "C-unwind" fn parse(tr: *mut u8, info: *mut u8, initial_version: u64, end_version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if ht::len(info.add(TCI_TABLES)) != 0 || (*f::<Vec3>(info, TCI_COLLECTIONS)).len_bytes() != 0 {
            let mut o = Observer::new(info);
            let mut parse = |input: &mut dyn BlockStream<'_>| parse_transact_log(input, &mut o);
            Transaction::from_ptr(tr).parse_history(&mut parse, initial_version, end_version);
        }
    }
}
