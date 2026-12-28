//! Port of `object-store/object_store.cpp`: `realm::ObjectStore` (schema
//! versions, table naming, `schema_from_group`, `set_schema_keys`, the
//! `verify_*` checks and `apply_schema_changes` with its appliers), the
//! `Property` copy constructor, and the schema exception classes
//! (`SchemaValidationException`, `SchemaMismatchException`,
//! `InvalidReadOnlySchemaChangeException`,
//! `InvalidAdditiveSchemaChangeException`,
//! `InvalidExternalSchemaChangeException`; their vtables and typeinfo are in
//! exceptions.rs) plus `InvalidSchemaVersionException`'s constructor.
//!
//! The layouts are schema.rs's. A `SchemaChange` is its kind at 0 and the
//! alternative's pointers at 8, 16 and 24 (`AddIndex` keeps its `IndexType`
//! at 24).
//!
//! Several appliers take a `Property` by value (`make_property_optional`,
//! `make_property_required`, `add_search_index`, `remove_search_index`):
//! each copies the property before the table is looked up (GCC evaluates
//! the arguments right to left), and the copy's strings reach the heap.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub use crate::types::{StringData, TableRef};
use crate::libstdcxx::StdVec;
use crate::table::Table;
use crate::types::{MemRef, Mixed};
use super::object_schema::{property_destroy, type_string};
use super::schema::*;
use crate::cxx::PendingException;
use crate::db::{format_into, logger_log, p_bytes, p_int, p_string, p_uint, Printable, LEVEL_DEBUG};
use crate::exceptions::{exception_d2, logic_error_c2};
use crate::serializer::{s_append, s_bytes, throw_stale_accessor};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::null;
use crate::cluster_tree::tree_get as cluster_tree_get_ndx;
use crate::group::{
    do_get_table as group_do_get_table, group_key2ndx_checked, group_size,
    remove_table_by_key as group_remove_table, table_key_iterator_deref, table_key_iterator_inc,
    validate_primary_columns as group_validate_primary_columns,
};
use crate::obj::{get_t_int as obj_get_int, Obj};
use crate::object_store::object_schema::{object_schema_d1, object_type_print};
use crate::object_store::schema::{schema_d1, schema_vector_c1 as schema_from_vec};
use crate::table::columns::remove_column as table_remove_column;
use crate::table::index::{
    add_search_index as table_add_search_index, remove_search_index as table_remove_search_index,
};
use crate::table::misc::set_table_type as table_set_table_type;
use crate::table::nullability::set_nullability as table_set_nullability;
use crate::table::objects::{
    create_object as table_create_object, set_primary_key_column as table_set_primary_key_column,
};
use crate::table_ref::{const_table_ref_arrow, table_ref_arrow, table_ref_deref};
use crate::parser::qe::exports::x1401 as allocator_get_instance_version;
use crate::array_string_short::find_first as ass_find_first;
use crate::cluster_tree::tree_get_table_ref as cluster_tree_get_table_ref;
use crate::geospatial::table_get_column_key;
use crate::group::{
    add_table_with_primary_key as group_add_table_with_primary_key,
    do_add_table as group_do_add_table,
};
use crate::obj::get_column_key as obj_get_column_key;
use crate::object_store::schema::schema_compare;
use crate::table::columns::rename_column as table_rename_column;
use crate::table::objects::get_name as table_get_name;

const _: () = assert!(core::mem::size_of::<StringData>() == L::StringData_SIZE);

const _: () = assert!(core::mem::size_of::<TableRef>() == L::TableRef_SIZE);

/// `Obj` (0x40 bytes), opaque here.
#[repr(C, align(8))]
struct ObjBuf([u8; L::Obj_SIZE]);
const _: () = assert!(core::mem::size_of::<ObjBuf>() == L::Obj_SIZE);

/// `ClusterNode::State`
#[repr(C)]
struct State {
    split_key: i64,
    mem_addr: *mut u8,
    mem_ref: usize,
    index: usize,
}
const _: () = assert!(core::mem::size_of::<State>() == L::ClusterNodeState_SIZE);

const _: () = assert!(core::mem::size_of::<MemRef>() == 16);

/// `std::optional<CollectionType>` passed in one register: the value, then
/// the engaged flag at byte 4.
#[repr(C)]
#[derive(Clone, Copy)]
struct OptCollectionType {
    value: i32,
    engaged: u8,
    _pad: [u8; 3],
}
impl OptCollectionType {
    /// The 8 bytes as one little-endian word, as `add_column` takes them.
    const fn to_bits(self) -> u64 {
        (self.value as u32 as u64) | ((self.engaged as u64) << 32)
    }
}
const _: () = assert!(core::mem::size_of::<OptCollectionType>() == 8);
const NO_COLLECTION: OptCollectionType = OptCollectionType { value: 0, engaged: 0, _pad: [0; 3] };

/// `std::function<void()>`: functor storage, manager, invoker.
#[repr(C)]
pub struct StdFunction {
    functor: [u64; 2],
    manager: *const u8,
    invoker: Option<unsafe extern "C-unwind" fn(*const StdFunction)>,
}
const _: () = assert!(core::mem::size_of::<StdFunction>() == L::StdFunction_SIZE);

#[allow(clashing_extern_declarations)]
extern "C-unwind" {

    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
    #[link_name = "_ZSt25__throw_bad_function_callv"]
    fn throw_bad_function_call() -> !;
}
#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTIN5realm10LogicErrorE"]
    static TI_LOGIC_ERROR: u8;
}

use crate::abi::layout as L;

const NOT_VERSIONED: u64 = u64::MAX;
const NULL_COL_KEY: i64 = i64::MAX;
const NULL_OBJ_KEY: i64 = -1;

const METADATA_TABLE: &[u8] = b"metadata";
const VERSION_COLUMN: &[u8] = b"version";
const OBJECT_TABLE_PREFIX: &[u8] = b"class_";
const DEVELOPMENT_MODE_MSG: &[u8] =
    b"If your app is running in development mode, you can delete the realm and restart the app to update your schema.";

// DataType
const TYPE_INT: i32 = 0;
const TYPE_STRING: i32 = 2;

// Table::Type
const TABLE_TOP_LEVEL: i32 = 0;
const TABLE_EMBEDDED: i32 = 1;
const TABLE_TOP_LEVEL_ASYMMETRIC: i32 = 2;

// CollectionType
const COLL_LIST: i32 = 19;
const COLL_SET: i32 = 20;
const COLL_DICTIONARY: i32 = 21;

// SchemaMode
const MODE_READ_ONLY: u8 = 2;
const MODE_ADDITIVE_EXPLICIT: u8 = 6;
const MODE_MANUAL: u8 = 7;

// ErrorCodes
const ERR_ILLEGAL_OPERATION: i32 = 2007;
const ERR_SCHEMA_VALIDATION_FAILED: i32 = 2016;
const ERR_SCHEMA_MISMATCH: i32 = 2017;
const ERR_INVALID_SCHEMA_VERSION: i32 = 2018;
const ERR_INVALID_SCHEMA_CHANGE: i32 = 2019;
const ERR_INVALID_PROPERTY: i32 = 3009;
const ERR_NO_SUCH_TABLE: i32 = 3020;

// SchemaChange alternatives
const SC_OBJECT: usize = 8;
const SC_A: usize = 16;
const SC_B: usize = 24;

#[inline]
fn sd(s: &[u8]) -> StringData {
    StringData { data: s.as_ptr(), size: s.len() }
}
/// # Safety
///
/// `s` points to a live `std::string` that outlives the view.
#[inline]
unsafe fn sd_of(s: *const u8) -> StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sd(s_bytes(s))
    }
}
/// # Safety
///
/// `s` is null with size 0, or points to `size` bytes readable for `'a`.
#[inline]
unsafe fn sd_bytes<'a>(s: StringData) -> &'a [u8] {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if s.size == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(s.data, s.size)
        }
    }
}

/// Runs its closure when dropped: a scope guard, on every exit.
struct OnDrop<F: FnMut()>(F);
impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

// ---------------------------------------------------------------------------
// Group / Table inline helpers
// ---------------------------------------------------------------------------

/// `Group::check_attached()` (throws `StaleAccessor`).
///
/// # Safety
///
/// `g` points to a live `Group`.
#[inline]
unsafe fn check_attached(g: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !rd::<bool>(g, L::Group_m_attached) {
            throw_stale_accessor();
        }
    }
}

/// # Safety
///
/// `t` points to a live `Table`.
#[inline]
unsafe fn table_ref_of(t: *mut u8) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        TableRef { table: t, version: if t.is_null() { 0 } else { allocator_get_instance_version(t) } }
    }
}

/// `TableRef Group::get_table(StringData)` (inline).
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_get_table_by_name(g: *mut u8, name: StringData) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_attached(g);
        table_ref_of(crate::group::do_get_table_by_name(g, name.data, name.size))
    }
}

/// `TableRef Group::get_or_add_table(StringData, Table::Type)` (inline).
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_get_or_add_table(g: *mut u8, name: StringData, table_type: i32) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_attached(g);
        let mut t = crate::group::do_get_table_by_name(g, name.data, name.size);
        if t.is_null() {
            t = group_do_add_table(g, name, table_type, 1);
        }
        TableRef { table: t, version: allocator_get_instance_version(t) }
    }
}

/// `TableRef Group::add_table(StringData, Table::Type)` (inline): the name
/// must not be in use.
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_add_table(g: *mut u8, name: StringData, table_type: i32) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_attached(g);
        if ass_find_first(g.add(L::Group_m_table_names), name, 0, usize::MAX) != usize::MAX {
            crate::group::throw_table_name_in_use();
        }
        let t = group_do_add_table(g, name, table_type, 1);
        TableRef { table: t, version: allocator_get_instance_version(t) }
    }
}

/// `ConstTableRef Group::get_table(TableKey) const` (inline).
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_get_table_by_key(g: *const u8, key: u32) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        check_attached(g);
        let ndx = group_key2ndx_checked(g, key);
        table_ref_of(group_do_get_table(g as *mut u8, ndx))
    }
}

/// `StringData Group::get_table_name(TableKey) const` (inline).
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn group_get_table_name(g: *const u8, key: u32) -> StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ndx = group_key2ndx_checked(g, key);
        let s = crate::array_string_short::get(g.add(L::Group_m_table_names), ndx);
        StringData { data: s.data, size: s.size }
    }
}

/// `TableKeyIterator` (the range-for of `group.get_table_keys()`).
#[repr(C)]
struct TableKeyIter {
    group: *const u8,
    pos: usize,
    index_in_group: usize,
    key: u32,
}
const _: () = assert!(core::mem::size_of::<TableKeyIter>() == L::TableKeyIterator_SIZE);

/// `for (auto key : group.get_table_keys())`: the end is `size()` taken once.
/// `f` returns false to stop.
///
/// # Safety
///
/// `g` points to a live `Group`. It is not changed during the walk.
unsafe fn for_each_table_key(g: *const u8, mut f: impl FnMut(u32) -> bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut it = TableKeyIter { group: g, pos: 0, index_in_group: 0, key: L::TableKey_null_value };
        let end = group_size(g);
        while it.pos != end {
            let k = table_key_iterator_deref((&raw mut it).cast());
            if !f(k) {
                return;
            }
            table_key_iterator_inc((&raw mut it).cast());
        }
    }
}

/// # Safety
///
/// `t` points to a live `Table`.
#[inline]
unsafe fn table_key(t: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u32>(t, L::Table_m_key)
    }
}

/// `Table::get_object(size_t ndx)` (inline): `m_clusters.get(ndx, key)`.
///
/// # Safety
///
/// `ret` is storage for an `Obj`. `t` points to a live `Table`.
unsafe fn table_get_object_at(ret: *mut ObjBuf, t: *const u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let tree = t.add(L::Table_m_clusters);
        let mut k: i64 = NULL_OBJ_KEY;
        let mut st = State { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: 0 };
        cluster_tree_get_ndx((&raw mut st).cast(), tree, ndx, &mut k);
        let index = st.index;
        let tr = cluster_tree_get_table_ref(tree);
        crate::obj::ctor_c1(ret.cast(), tr.table, tr.version, st.mem_addr, st.mem_ref, k, index);
    }
}

// ---------------------------------------------------------------------------
// Property
// ---------------------------------------------------------------------------

/// `Property(const Property&) = default`: member by member; a throw destroys
/// the strings already copied.
///
/// # Safety
///
/// `dst` is storage for a `Property`; `src` points to a live one.
unsafe fn property_copy(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_from_bytes(dst.add(P_NAME), s_bytes(src.add(P_NAME)));
        let g1 = OnUnwind(|| std_string_dispose(dst.add(P_NAME)));
        std_string_from_bytes(dst.add(P_PUBLIC_NAME), s_bytes(src.add(P_PUBLIC_NAME)));
        let g2 = OnUnwind(|| std_string_dispose(dst.add(P_PUBLIC_NAME)));
        wr::<u16>(dst, P_TYPE, rd::<u16>(src, P_TYPE));
        std_string_from_bytes(dst.add(P_OBJECT_TYPE), s_bytes(src.add(P_OBJECT_TYPE)));
        let g3 = OnUnwind(|| std_string_dispose(dst.add(P_OBJECT_TYPE)));
        std_string_from_bytes(dst.add(P_LINK_ORIGIN), s_bytes(src.add(P_LINK_ORIGIN)));
        core::mem::forget(g3);
        core::mem::forget(g2);
        core::mem::forget(g1);
        wr::<u8>(dst, P_IS_PRIMARY, rd::<u8>(src, P_IS_PRIMARY));
        wr::<u8>(dst, P_IS_INDEXED, rd::<u8>(src, P_IS_INDEXED));
        wr::<u8>(dst, P_IS_FULLTEXT, rd::<u8>(src, P_IS_FULLTEXT));
        wr::<i64>(dst, P_COLUMN_KEY, rd::<i64>(src, P_COLUMN_KEY));
    }
}

/// # Safety
///
/// `dst` is storage for a `Property`; `src` points to a live one.
#[export_name = "_ZN5realm8PropertyC2ERKS0_"]
pub unsafe extern "C-unwind" fn property_c2(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        property_copy(dst, src)
    }
}
/// # Safety
///
/// `dst` is storage for a `Property`; `src` points to a live one.
#[export_name = "_ZN5realm8PropertyC1ERKS0_"]
pub unsafe extern "C-unwind" fn property_c1(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        property_copy(dst, src)
    }
}

/// A by-value `Property` argument: copied in place, destroyed with the scope.
#[allow(dead_code)]
struct PropertyCopy([u64; PROPERTY_SIZE / 8]);
impl PropertyCopy {
    /// Copy-constructs `src` into `slot` and returns its guard.
    ///
    /// # Safety
    ///
    /// `src` points to a live `Property`. `slot` stays alive, at the same
    /// address and untouched, until the returned guard drops.
    unsafe fn new(slot: &mut core::mem::MaybeUninit<PropertyCopy>, src: *const u8) -> PropertyGuard {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            let p = slot.as_mut_ptr() as *mut u8;
            property_copy(p, src);
            PropertyGuard(p)
        }
    }
}
struct PropertyGuard(*mut u8);
impl PropertyGuard {
    fn ptr(&self) -> *mut u8 {
        self.0
    }
}
impl Drop for PropertyGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is armed only while it owns what it releases.
        unsafe { property_destroy(self.0) }
    }
}

// ---------------------------------------------------------------------------
// anonymous-namespace helpers
// ---------------------------------------------------------------------------

/// `create_metadata_tables(group)`
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn create_metadata_tables(g: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let meta = group_get_or_add_table(g, sd(METADATA_TABLE), TABLE_TOP_LEVEL);
        let t = table_ref_arrow((&raw const meta).cast());
        if rd::<usize>(t, L::Table_m_spec + L::Spec_m_num_public_columns) == 0 {
            let t = table_ref_arrow((&raw const meta).cast());
            crate::table::columns::add_column(Table::from_ptr(t), TYPE_INT, sd(VERSION_COLUMN), 0, NO_COLLECTION.to_bits(), TYPE_STRING);
            let t = table_ref_arrow((&raw const meta).cast());
            // create_object(ObjKey(), FieldValues{}): an empty vector, freed if
            // it ever held storage.
            let obj = table_create_object(Table::from_ptr(t), NULL_OBJ_KEY, &StdVec::EMPTY);
            let col = obj_get_column_key((&raw const obj).cast(), sd(VERSION_COLUMN));
            obj.set_value(col, Mixed::from_int(NOT_VERSIONED as i64), false);
        }
    }
}

/// `set_schema_version(group, version)` (the file-local one)
///
/// # Safety
///
/// `g` points to a live `Group`.
unsafe fn set_version(g: *mut u8, version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = group_get_table_by_name(g, sd(METADATA_TABLE));
        let tp = table_ref_arrow((&raw const t).cast());
        let mut obj = core::mem::MaybeUninit::<ObjBuf>::uninit();
        table_get_object_at(obj.as_mut_ptr(), tp, 0);
        let col = obj_get_column_key(obj.as_ptr().cast(), sd(VERSION_COLUMN));
        (*obj.as_ptr().cast::<Obj>()).set_value(col, Mixed::from_int(version as i64), false);
    }
}

/// `to_core_type(PropertyType)`
fn to_core_type(t: u16) -> i32 {
    match t & !PT_FLAGS {
        0 => 0,   // Int
        1 => 1,   // Bool
        5 => 9,   // Float
        6 => 10,  // Double
        2 => 2,   // String
        4 => 8,   // Date -> Timestamp
        3 => 4,   // Data -> Binary
        10 => 15, // ObjectId
        11 => 11, // Decimal
        12 => 17, // UUID
        9 => 6,   // Mixed
        // REALM_COMPILER_HINT_UNREACHABLE upstream; a checked panic here
        // keeps this safe fn sound for any argument.
        _ => unreachable!("to_core_type: invalid PropertyType {t}"),
    }
}

/// `process_collection(property)`
///
/// # Safety
///
/// `p` points to a live `Property`.
unsafe fn process_collection(p: *const u8) -> OptCollectionType {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = prop_type(p);
        let value = if is_array(t) {
            COLL_LIST
        } else if is_set(t) {
            COLL_SET
        } else if is_dictionary(t) {
            COLL_DICTIONARY
        } else {
            return NO_COLLECTION;
        };
        OptCollectionType { value, engaged: 1, _pad: [0; 3] }
    }
}

/// `add_column(group, table, property)`
///
/// # Safety
///
/// `g` points to a live `Group`. `table` points to a live `Table`. `p` points to a live `Property`.
unsafe fn add_column(g: *mut u8, table: *mut u8, p: *const u8) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<u8>(p, P_IS_PRIMARY) != 0 {
            let col = table_get_column_key(table, sd_of(p.add(P_NAME)));
            if col != NULL_COL_KEY {
                return col;
            }
        }
        let collection = process_collection(p);
        let t = prop_type(p);
        if pt_eq(t, PT_OBJECT) {
            let mut name = [0u64; 4];
            let n = name.as_mut_ptr() as *mut u8;
            table_name_into(n, sd_of(p.add(P_OBJECT_TYPE)));
            let _g = OnDrop(|| std_string_dispose(n));
            let link_table = group_get_table_by_name(g, sd_of(n));
            let target = table_ref_deref((&raw const link_table).cast());
            crate::table::columns::add_link_column(Table::from_ptr(table), Table::from_ptr(target), sd_of(p.add(P_NAME)), collection.to_bits(), TYPE_STRING)
        } else {
            let key = crate::table::columns::add_column(Table::from_ptr(table), to_core_type(t), sd_of(p.add(P_NAME)), is_nullable(t) as u32, collection.to_bits(), TYPE_STRING);
            if requires_index(p) {
                table_add_search_index(Table::from_ptr(table), key, INDEX_GENERAL as i32);
            } else if requires_fulltext_index(p) {
                table_add_search_index(Table::from_ptr(table), key, INDEX_FULLTEXT as i32);
            }
            key
        }
    }
}

/// `replace_column(group, table, old_property, new_property)`
///
/// # Safety
///
/// `g` points to a live `Group`. `table` points to a live `Table`. `old` and `new` point to live `Property`s.
unsafe fn replace_column(g: *mut u8, table: *mut u8, old: *const u8, new: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_remove_column(Table::from_ptr(table), rd::<i64>(old, P_COLUMN_KEY));
        add_column(g, table, new);
    }
}

/// `create_table(group, object_schema)`
///
/// # Safety
///
/// `g` points to a live `Group`. `os` points to a live `ObjectSchema`.
unsafe fn create_table(g: *mut u8, os: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut name = [0u64; 4];
        let n = name.as_mut_ptr() as *mut u8;
        table_name_into(n, sd_of(os.add(OS_NAME)));
        let _g = OnDrop(|| std_string_dispose(n));
        let existing = group_get_table_by_name(g, sd_of(n));
        if crate::table_ref::const_table_ref_bool((&raw const existing).cast()) {
            return;
        }
        let pk = { let n = sd_of(os.add(OS_PRIMARY_KEY)); crate::object_store::object_schema::property_for_name_const(os, n.data, n.size) };
        let ty = os_table_type(os) as i32;
        if !pk.is_null() {
            let pt = prop_type(pk);
            let table_type = if ty == TABLE_TOP_LEVEL_ASYMMETRIC { TABLE_TOP_LEVEL_ASYMMETRIC } else { TABLE_TOP_LEVEL };
            group_add_table_with_primary_key(g, sd_of(n), to_core_type(pt), sd_of(pk.add(P_NAME)), is_nullable(pt) as u32, table_type);
        } else if ty == TABLE_EMBEDDED {
            group_add_table(g, sd_of(n), TABLE_EMBEDDED);
        } else {
            let table_type = if ty == TABLE_TOP_LEVEL_ASYMMETRIC { TABLE_TOP_LEVEL_ASYMMETRIC } else { TABLE_TOP_LEVEL };
            group_get_or_add_table(g, sd_of(n), table_type);
        }
    }
}

/// `add_initial_columns(group, object_schema)`
///
/// # Safety
///
/// `g` points to a live `Group`. `os` points to a live `ObjectSchema`.
unsafe fn add_initial_columns(g: *mut u8, os: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut name = [0u64; 4];
        let n = name.as_mut_ptr() as *mut u8;
        table_name_into(n, sd_of(os.add(OS_NAME)));
        let _g = OnDrop(|| std_string_dispose(n));
        let table = group_get_table_by_name(g, sd_of(n));
        let persisted = os.add(OS_PERSISTED);
        let (mut p, e) = (vbegin(persisted) as *const u8, vend(persisted) as *const u8);
        while p != e {
            add_column(g, table_ref_deref((&raw const table).cast()), p);
            p = p.add(PROPERTY_SIZE);
        }
    }
}

/// `make_property_optional(table, Property property)` on the copy `p`.
///
/// # Safety
///
/// `table` points to a live `Table`. `p` points to a live `Property`.
unsafe fn make_property_optional(table: *mut u8, p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr::<u16>(p, P_TYPE, prop_type(p) | PT_NULLABLE);
        let col = table_set_nullability(Table::from_ptr(table), rd::<i64>(p, P_COLUMN_KEY), 1, 0);
        wr::<i64>(p, P_COLUMN_KEY, col);
    }
}

/// `make_property_required(group, table, Property property)` on the copy `p`.
///
/// # Safety
///
/// `g` points to a live `Group`. `table` points to a live `Table`. `p` points to a live `Property`.
unsafe fn make_property_required(g: *mut u8, table: *mut u8, p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr::<u16>(p, P_TYPE, prop_type(p) & !PT_NULLABLE);
        table_remove_column(Table::from_ptr(table), rd::<i64>(p, P_COLUMN_KEY));
        let col = add_column(g, table, p);
        wr::<i64>(p, P_COLUMN_KEY, col);
    }
}

/// `add_search_index(table, Property property, type)` on the copy `p`.
///
/// # Safety
///
/// `table` points to a live `Table`. `p` points to a live `Property`.
unsafe fn add_search_index(table: *mut u8, p: *const u8, ty: i32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let col = table_get_column_key(table, sd_of(p.add(P_NAME)));
        table_add_search_index(Table::from_ptr(table), col, ty);
    }
}

/// `remove_search_index(table, Property property)` on the copy `p`.
///
/// # Safety
///
/// `table` points to a live `Table`. `p` points to a live `Property`.
unsafe fn remove_search_index(table: *mut u8, p: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let col = table_get_column_key(table, sd_of(p.add(P_NAME)));
        table_remove_search_index(Table::from_ptr(table), col);
    }
}

/// `set_primary_key(table, property)`
///
/// # Safety
///
/// `table` points to a live `Table`. `p` is null or a live `Property`.
unsafe fn set_primary_key(table: *mut u8, p: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut col = NULL_COL_KEY;
        if !p.is_null() {
            col = table_get_column_key(table, sd_of(p.add(P_NAME)));
        }
        table_set_primary_key_column(Table::from_ptr(table), col);
    }
}

/// `TableHelper`: the table of the last object schema asked for.
struct TableHelper {
    group: *mut u8,
    current: *const u8,
    table: TableRef,
}
impl TableHelper {
    fn new(group: *mut u8) -> Self {
        TableHelper { group, current: null(), table: TableRef::NULL }
    }
    /// # Safety
    ///
    /// `self.group` points to a live `Group`; `os` points to a live `ObjectSchema`.
    unsafe fn get(&mut self, os: *const u8) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            if os != self.current {
                self.table = table_for_object_type_mut(self.group, sd_of(os.add(OS_NAME)));
                self.current = os;
            }
            table_ref_deref((&raw const self.table).cast())
        }
    }
}

// ---------------------------------------------------------------------------
// ObjectStore: versions and names
// ---------------------------------------------------------------------------

/// `static void ObjectStore::set_schema_version(Group&, uint64_t)`
///
/// # Safety
///
/// `g` points to a live `Group`.
#[export_name = "_ZN5realm11ObjectStore18set_schema_versionERNS_5GroupEm"]
pub unsafe extern "C-unwind" fn set_schema_version(g: *mut u8, version: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        create_metadata_tables(g);
        set_version(g, version);
    }
}

/// `static uint64_t ObjectStore::get_schema_version(Group const&)`
///
/// # Safety
///
/// `g` points to a live `Group`.
#[export_name = "_ZN5realm11ObjectStore18get_schema_versionERKNS_5GroupE"]
pub unsafe extern "C-unwind" fn get_schema_version(g: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = group_get_table_by_name(g as *mut u8, sd(METADATA_TABLE));
        if !crate::table_ref::const_table_ref_bool((&raw const t).cast()) {
            return NOT_VERSIONED;
        }
        let tp = const_table_ref_arrow((&raw const t).cast());
        if rd::<usize>(tp, L::Table_m_spec + L::Spec_m_num_public_columns) == 0 {
            return NOT_VERSIONED;
        }
        let tp = const_table_ref_arrow((&raw const t).cast());
        let mut obj = core::mem::MaybeUninit::<ObjBuf>::uninit();
        table_get_object_at(obj.as_mut_ptr(), tp, 0);
        let col = obj_get_column_key(obj.as_ptr().cast(), sd(VERSION_COLUMN));
        obj_get_int(obj.as_ptr().cast(), col) as u64
    }
}

/// `static StringData ObjectStore::object_type_for_table_name(StringData)`
///
/// # Safety
///
/// `name` is null with size 0, or points to `size` readable bytes.
#[export_name = "_ZN5realm11ObjectStore26object_type_for_table_nameENS_10StringDataE"]
pub unsafe extern "C-unwind" fn object_type_for_table_name(name: StringData) -> StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let b = sd_bytes(name);
        if b.starts_with(OBJECT_TABLE_PREFIX) {
            return StringData { data: name.data.add(OBJECT_TABLE_PREFIX.len()), size: name.size - OBJECT_TABLE_PREFIX.len() };
        }
        StringData { data: null(), size: 0 }
    }
}

/// `std::string(c_object_table_prefix) + std::string(object_type)` into the
/// uninitialized `ret`: the right operand is built first; `operator+(string&&,
/// string&&)` inserts into the right operand when only it has the room, and
/// otherwise appends to the left one (growing it through `_M_mutate`). The
/// result is moved out and both temporaries are destroyed.
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `object_type` is null with size 0, or points to `size` readable bytes.
unsafe fn table_name_into(ret: *mut u8, object_type: StringData) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut rb = [0u64; 4];
        let rhs = rb.as_mut_ptr() as *mut u8;
        std_string_from_bytes(rhs, sd_bytes(object_type));
        let _gr = OnDrop(|| std_string_dispose(rhs));
        let mut lb = [0u64; 4];
        let lhs = lb.as_mut_ptr() as *mut u8;
        std_string_from_bytes(lhs, OBJECT_TABLE_PREFIX);
        let _gl = OnDrop(|| std_string_dispose(lhs));
        let size = crate::serializer::s_len(lhs) + crate::serializer::s_len(rhs);
        let src = if size > crate::serializer::s_cap(lhs) && size <= crate::serializer::s_cap(rhs) {
            // rhs.insert(0, lhs): there is room, so the bytes shift in place.
            let n = crate::serializer::s_len(lhs);
            let old = crate::serializer::s_len(rhs);
            let p = crate::serializer::s_ptr(rhs);
            core::ptr::copy(p, p.add(n), old + 1);
            core::ptr::copy_nonoverlapping(crate::serializer::s_ptr(lhs), p, n);
            crate::serializer::s_set_len(rhs, size);
            rhs
        } else {
            s_append(lhs, s_bytes(rhs));
            lhs
        };
        crate::serializer::s_move_construct(ret, src);
    }
}

/// `static std::string ObjectStore::table_name_for_object_type(StringData)`
///
/// # Safety
///
/// `ret` is storage for a `std::string`. `object_type` is null with size 0, or points to `size` readable bytes.
#[export_name = "_ZN5realm11ObjectStore26table_name_for_object_typeB5cxx11ENS_10StringDataE"]
pub unsafe extern "C-unwind" fn table_name_for_object_type(ret: *mut u8, object_type: StringData) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_name_into(ret, object_type);
        ret
    }
}

/// # Safety
///
/// `g` points to a live `Group`. `object_type` is null with size 0, or `size` readable bytes.
unsafe fn table_for_object_type_mut(g: *mut u8, object_type: StringData) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut name = [0u64; 4];
        let n = name.as_mut_ptr() as *mut u8;
        table_name_into(n, object_type);
        let _g = OnDrop(|| std_string_dispose(n));
        group_get_table_by_name(g, sd_of(n))
    }
}

/// `static TableRef ObjectStore::table_for_object_type(Group&, StringData)`
///
/// # Safety
///
/// `g` points to a live `Group`. `object_type` is null with size 0, or `size` readable bytes.
#[export_name = "_ZN5realm11ObjectStore21table_for_object_typeERNS_5GroupENS_10StringDataE"]
pub unsafe extern "C-unwind" fn table_for_object_type(g: *mut u8, object_type: StringData) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_for_object_type_mut(g, object_type)
    }
}

/// `static ConstTableRef ObjectStore::table_for_object_type(Group const&, StringData)`
///
/// # Safety
///
/// `g` points to a live `Group`. `object_type` is null with size 0, or `size` readable bytes.
#[export_name = "_ZN5realm11ObjectStore21table_for_object_typeERKNS_5GroupENS_10StringDataE"]
pub unsafe extern "C-unwind" fn table_for_object_type_const(g: *const u8, object_type: StringData) -> TableRef {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_for_object_type_mut(g as *mut u8, object_type)
    }
}

// ---------------------------------------------------------------------------
// SchemaDifferenceExplainer and the verifiers
// ---------------------------------------------------------------------------

/// `errors.emplace_back(fmt, args...)`: formatted straight into the new
/// element, after any reallocation.
///
/// # Safety
///
/// `errors` points to a valid `std::vector<std::string>`; every pointer in `values` is readable.
unsafe fn emplace(errors: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vector_push(errors, STR, &[0], usize::MAX / 2 / STR, c"vector::_M_realloc_insert", &mut |p| format_into(p, fmt, values));
    }
}

/// # Safety
///
/// `c` points to a live `SchemaChange`.
#[inline]
unsafe fn sc_kind(c: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u32>(c, 0)
    }
}
/// # Safety
///
/// `c` points to a live `SchemaChange` with a pointer at `off`.
#[inline]
unsafe fn sc_ptr(c: *const u8, off: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<*const u8>(c, off)
    }
}
/// # Safety
///
/// `c` points to a live `SchemaChange` whose first pointer is an `ObjectSchema`.
#[inline]
unsafe fn obj_name(c: *const u8) -> Printable {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        p_string(sc_ptr(c, SC_OBJECT).add(OS_NAME))
    }
}
/// # Safety
///
/// `p` points to a live `Property`.
#[inline]
unsafe fn prop_name(p: *const u8) -> Printable {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        p_string(p.add(P_NAME))
    }
}

/// `util::Printable(ObjectSchema::ObjectType)`'s callback.
///
/// # Safety
///
/// `os` points to a live `std::ostream`; `data` points to a readable `ObjectType` byte.
unsafe extern "C-unwind" fn print_object_type(os: *mut u8, data: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_type_print(os, *data as u32);
    }
}

/// The `SchemaDifferenceExplainer` member for `change`.
///
/// # Safety
///
/// `errors` points to a valid `std::vector<std::string>`; `c` points to a live `SchemaChange`.
unsafe fn explain(errors: *mut u8, c: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        match sc_kind(c) {
            ADD_TABLE => emplace(errors, c"Class '%1' has been added.", &[obj_name(c)]),
            REMOVE_TABLE | ADD_INITIAL_PROPERTIES => {}
            CHANGE_TABLE_TYPE => emplace(
                errors,
                c"Class '%1' has been changed from %2 to %3.",
                &[
                    obj_name(c),
                    crate::db::p_callback(sc_ptr(c, SC_A), print_object_type),
                    crate::db::p_callback(sc_ptr(c, SC_B), print_object_type),
                ],
            ),
            ADD_PROPERTY => emplace(errors, c"Property '%1.%2' has been added.", &[obj_name(c), prop_name(sc_ptr(c, SC_A))]),
            REMOVE_PROPERTY => emplace(errors, c"Property '%1.%2' has been removed.", &[obj_name(c), prop_name(sc_ptr(c, SC_A))]),
            CHANGE_PROPERTY_TYPE => {
                // The arguments are built right to left: the new type string,
                // then the old one; they are destroyed in the reverse order.
                let (old, new) = (sc_ptr(c, SC_A), sc_ptr(c, SC_B));
                let mut nb = [0u64; 4];
                let nt = nb.as_mut_ptr() as *mut u8;
                type_string(nt, new);
                let _gn = OnDrop(|| std_string_dispose(nt));
                let mut ob = [0u64; 4];
                let ot = ob.as_mut_ptr() as *mut u8;
                type_string(ot, old);
                let _go = OnDrop(|| std_string_dispose(ot));
                emplace(
                    errors,
                    c"Property '%1.%2' has been changed from '%3' to '%4'.",
                    &[obj_name(c), prop_name(new), p_string(ot), p_string(nt)],
                );
            }
            MAKE_PROPERTY_NULLABLE => {
                emplace(errors, c"Property '%1.%2' has been made optional.", &[obj_name(c), prop_name(sc_ptr(c, SC_A))])
            }
            MAKE_PROPERTY_REQUIRED => {
                emplace(errors, c"Property '%1.%2' has been made required.", &[obj_name(c), prop_name(sc_ptr(c, SC_A))])
            }
            CHANGE_PRIMARY_KEY => {
                let os = sc_ptr(c, SC_OBJECT);
                let p = sc_ptr(c, SC_A);
                if !p.is_null() && crate::serializer::s_len(os.add(OS_PRIMARY_KEY)) != 0 {
                    emplace(
                        errors,
                        c"Primary Key for class '%1' has changed from '%2' to '%3'.",
                        &[obj_name(c), p_string(os.add(OS_PRIMARY_KEY)), prop_name(p)],
                    );
                } else if !p.is_null() {
                    emplace(errors, c"Primary Key for class '%1' has been added.", &[obj_name(c)]);
                } else {
                    emplace(errors, c"Primary Key for class '%1' has been removed.", &[obj_name(c)]);
                }
            }
            ADD_INDEX => emplace(errors, c"Property '%1.%2' has been made indexed.", &[obj_name(c), prop_name(sc_ptr(c, SC_A))]),
            REMOVE_INDEX => emplace(errors, c"Property '%1.%2' has been made unindexed.", &[obj_name(c), prop_name(sc_ptr(c, SC_A))]),
            _ => {}
        }
    }
}

/// The exception classes thrown by `verify_no_errors<ErrorType>`.
#[derive(Clone, Copy)]
enum ErrorType {
    Mismatch,
    ReadOnly,
    Additive,
    External,
}

/// `verify_no_errors<ErrorType>(verifier, changes)`: every change goes to
/// `visit` (which explains it into `errors` or handles it), then a non-empty
/// error list is thrown.
///
/// # Safety
///
/// `changes` points to a valid `std::vector<SchemaChange>`.
unsafe fn verify_no_errors(changes: *const u8, ty: ErrorType, visit: &mut dyn FnMut(*mut u8, *const u8)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut eb = [0u64; VECTOR_SIZE / 8];
        let errors = eb.as_mut_ptr() as *mut u8;
        vinit(errors);
        let _g = OnDrop(|| vector_destroy_strings(errors));
        let (mut c, e) = (vbegin(changes) as *const u8, vend(changes) as *const u8);
        while c != e {
            visit(errors, c);
            c = c.add(SCHEMA_CHANGE_SIZE);
        }
        if vlen(errors, STR) != 0 {
            let exc = PendingException::new(SVE_SIZE);
            use crate::exceptions as X;
            let (ctor, ti, d1): (unsafe fn(*mut u8, *const u8), *const u8, unsafe extern "C" fn(*mut u8)) = match ty {
                ErrorType::Mismatch => (schema_mismatch_ctor, X::SchemaMismatchException::TI.as_ptr().cast(), X::SchemaMismatchException::d1),
                ErrorType::ReadOnly => (
                    read_only_ctor,
                    X::InvalidReadOnlySchemaChangeException::TI.as_ptr().cast(),
                    X::InvalidReadOnlySchemaChangeException::d1,
                ),
                ErrorType::Additive => (
                    additive_ctor,
                    X::InvalidAdditiveSchemaChangeException::TI.as_ptr().cast(),
                    X::InvalidAdditiveSchemaChangeException::d1,
                ),
                ErrorType::External => (
                    external_ctor,
                    X::InvalidExternalSchemaChangeException::TI.as_ptr().cast(),
                    X::InvalidExternalSchemaChangeException::d1,
                ),
            };
            ctor(exc.ptr(), errors);
            exc.throw(ti, d1);
        }
    }
}

/// `static bool ObjectStore::needs_migration(std::vector<SchemaChange> const&)`
///
/// # Safety
///
/// `changes` points to a valid `std::vector<SchemaChange>`.
#[export_name = "_ZN5realm11ObjectStore15needs_migrationERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn needs_migration(changes: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (mut c, e) = (vbegin(changes) as *const u8, vend(changes) as *const u8);
        while c != e {
            match sc_kind(c) {
                ADD_PROPERTY | CHANGE_TABLE_TYPE | CHANGE_PRIMARY_KEY | CHANGE_PROPERTY_TYPE | MAKE_PROPERTY_NULLABLE
                | MAKE_PROPERTY_REQUIRED | REMOVE_PROPERTY => return true,
                _ => {}
            }
            c = c.add(SCHEMA_CHANGE_SIZE);
        }
        false
    }
}

/// `static void ObjectStore::verify_no_changes_required(std::vector<SchemaChange> const&)`
///
/// # Safety
///
/// `changes` points to a valid `std::vector<SchemaChange>`.
#[export_name = "_ZN5realm11ObjectStore26verify_no_changes_requiredERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_no_changes_required(changes: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_no_errors(changes, ErrorType::Mismatch, &mut |errors, c| explain(errors, c));
    }
}

/// `static void ObjectStore::verify_no_migration_required(std::vector<SchemaChange> const&)`
///
/// # Safety
///
/// `changes` points to a valid `std::vector<SchemaChange>`.
#[export_name = "_ZN5realm11ObjectStore28verify_no_migration_requiredERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_no_migration_required(changes: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_no_errors(changes, ErrorType::Mismatch, &mut |errors, c| match sc_kind(c) {
            ADD_TABLE | ADD_INITIAL_PROPERTIES | ADD_INDEX | REMOVE_INDEX => {}
            _ => explain(errors, c),
        });
    }
}

/// `static bool ObjectStore::verify_valid_additive_changes(std::vector<SchemaChange> const&, bool)`
///
/// # Safety
///
/// `changes` points to a valid `std::vector<SchemaChange>`.
#[export_name = "_ZN5realm11ObjectStore29verify_valid_additive_changesERKSt6vectorINS_12SchemaChangeESaIS2_EEb"]
pub unsafe extern "C-unwind" fn verify_valid_additive_changes(changes: *const u8, update_indexes: u32) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let update_indexes = update_indexes as u8 != 0;
        let mut index_changes = false;
        let mut other_changes = false;
        verify_no_errors(changes, ErrorType::Additive, &mut |errors, c| match sc_kind(c) {
            ADD_TABLE | ADD_INITIAL_PROPERTIES | ADD_PROPERTY => other_changes = true,
            REMOVE_PROPERTY => {}
            ADD_INDEX | REMOVE_INDEX => index_changes = true,
            _ => explain(errors, c),
        });
        other_changes || (index_changes && update_indexes)
    }
}

/// `static void ObjectStore::verify_valid_external_changes(std::vector<SchemaChange> const&)`
///
/// # Safety
///
/// `changes` points to a valid `std::vector<SchemaChange>`.
#[export_name = "_ZN5realm11ObjectStore29verify_valid_external_changesERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_valid_external_changes(changes: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_no_errors(changes, ErrorType::External, &mut |errors, c| match sc_kind(c) {
            ADD_TABLE | ADD_INITIAL_PROPERTIES | ADD_PROPERTY | ADD_INDEX | REMOVE_INDEX => {}
            REMOVE_TABLE => emplace(errors, c"Class '%1' has been removed.", &[obj_name(c)]),
            _ => explain(errors, c),
        });
    }
}

/// `static void ObjectStore::verify_compatible_for_immutable_and_readonly(std::vector<SchemaChange> const&)`
///
/// # Safety
///
/// `changes` points to a valid `std::vector<SchemaChange>`.
#[export_name = "_ZN5realm11ObjectStore44verify_compatible_for_immutable_and_readonlyERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_compatible_for_immutable_and_readonly(changes: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_no_errors(changes, ErrorType::ReadOnly, &mut |errors, c| match sc_kind(c) {
            ADD_TABLE | ADD_INITIAL_PROPERTIES | CHANGE_TABLE_TYPE | REMOVE_PROPERTY | ADD_INDEX | REMOVE_INDEX => {}
            _ => explain(errors, c),
        });
    }
}

// ---------------------------------------------------------------------------
// Appliers
// ---------------------------------------------------------------------------

/// `apply_non_migration_changes(group, changes)`
///
/// # Safety
///
/// `g` points to a live `Group`. `changes` points to a valid `std::vector<SchemaChange>`.
unsafe fn apply_non_migration_changes(g: *mut u8, changes: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut table = TableHelper::new(g);
        let tp: *mut TableHelper = &mut table;
        verify_no_errors(changes, ErrorType::Mismatch, &mut |errors, c| {
            let os = sc_ptr(c, SC_OBJECT);
            match sc_kind(c) {
                ADD_TABLE => create_table(g, os),
                ADD_INITIAL_PROPERTIES => add_initial_columns(g, os),
                ADD_INDEX => {
                    let p = sc_ptr(c, SC_A);
                    let ty = rd::<i32>(c, SC_B);
                    let t = (*tp).get(os);
                    table_add_search_index(Table::from_ptr(t), rd::<i64>(p, P_COLUMN_KEY), ty);
                }
                REMOVE_INDEX => {
                    let p = sc_ptr(c, SC_A);
                    let t = (*tp).get(os);
                    table_remove_search_index(Table::from_ptr(t), rd::<i64>(p, P_COLUMN_KEY));
                }
                _ => explain(errors, c),
            }
        });
    }
}

/// The appliers of `create_initial_tables` and `apply_pre_migration_changes`.
/// They differ in `ChangeTableType`, `RemoveProperty` and `ChangePrimaryKey`.
#[derive(Clone, Copy, PartialEq)]
enum Applier {
    InitialTables,
    PreMigration,
}

/// # Safety
///
/// `g` points to a live `Group`. `changes` points to a valid `std::vector<SchemaChange>`.
unsafe fn apply_changes(g: *mut u8, changes: *const u8, which: Applier) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut table = TableHelper::new(g);
        let (mut c, e) = (vbegin(changes) as *const u8, vend(changes) as *const u8);
        while c != e {
            let os = sc_ptr(c, SC_OBJECT);
            let a = sc_ptr(c, SC_A);
            match sc_kind(c) {
                ADD_TABLE => create_table(g, os),
                REMOVE_TABLE => {}
                CHANGE_TABLE_TYPE => {
                    if which == Applier::InitialTables {
                        let t = table.get(os);
                        table_set_table_type(Table::from_ptr(t), *sc_ptr(c, SC_B) as u32, 0);
                    }
                }
                ADD_INITIAL_PROPERTIES => add_initial_columns(g, os),
                ADD_PROPERTY => {
                    let t = table.get(os);
                    add_column(g, t, a);
                }
                REMOVE_PROPERTY => {
                    if which == Applier::InitialTables {
                        let t = table.get(os);
                        table_remove_column(Table::from_ptr(t), rd::<i64>(a, P_COLUMN_KEY));
                    }
                }
                MAKE_PROPERTY_NULLABLE => {
                    let mut slot = core::mem::MaybeUninit::uninit();
                    let p = PropertyCopy::new(&mut slot, a);
                    let t = table.get(os);
                    make_property_optional(t, p.ptr());
                }
                MAKE_PROPERTY_REQUIRED => {
                    let mut slot = core::mem::MaybeUninit::uninit();
                    let p = PropertyCopy::new(&mut slot, a);
                    let t = table.get(os);
                    make_property_required(g, t, p.ptr());
                }
                CHANGE_PRIMARY_KEY => {
                    let t = table.get(os);
                    if which == Applier::InitialTables {
                        set_primary_key(t, a);
                    } else {
                        table_set_primary_key_column(Table::from_ptr(t), NULL_COL_KEY);
                    }
                }
                ADD_INDEX => {
                    let ty = rd::<i32>(c, SC_B);
                    let mut slot = core::mem::MaybeUninit::uninit();
                    let p = PropertyCopy::new(&mut slot, a);
                    let t = table.get(os);
                    add_search_index(t, p.ptr(), ty);
                }
                REMOVE_INDEX => {
                    let mut slot = core::mem::MaybeUninit::uninit();
                    let p = PropertyCopy::new(&mut slot, a);
                    let t = table.get(os);
                    remove_search_index(t, p.ptr());
                }
                CHANGE_PROPERTY_TYPE => {
                    let t = table.get(os);
                    replace_column(g, t, a, sc_ptr(c, SC_B));
                }
                _ => {}
            }
            c = c.add(SCHEMA_CHANGE_SIZE);
        }
    }
}

/// `static void ObjectStore::apply_additive_changes(Group&, std::vector<SchemaChange> const&, bool)`
///
/// # Safety
///
/// `g` points to a live `Group`. `changes` points to a valid `std::vector<SchemaChange>`.
#[export_name = "_ZN5realm11ObjectStore22apply_additive_changesERNS_5GroupERKSt6vectorINS_12SchemaChangeESaIS5_EEb"]
pub unsafe extern "C-unwind" fn apply_additive_changes(g: *mut u8, changes: *const u8, update_indexes: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let update_indexes = update_indexes as u8 != 0;
        let mut table = TableHelper::new(g);
        let (mut c, e) = (vbegin(changes) as *const u8, vend(changes) as *const u8);
        while c != e {
            let os = sc_ptr(c, SC_OBJECT);
            let a = sc_ptr(c, SC_A);
            match sc_kind(c) {
                ADD_TABLE => create_table(g, os),
                ADD_INITIAL_PROPERTIES => add_initial_columns(g, os),
                ADD_PROPERTY => {
                    let t = table.get(os);
                    add_column(g, t, a);
                }
                ADD_INDEX => {
                    if update_indexes {
                        let ty = rd::<i32>(c, SC_B);
                        let mut slot = core::mem::MaybeUninit::uninit();
                        let p = PropertyCopy::new(&mut slot, a);
                        let t = table.get(os);
                        add_search_index(t, p.ptr(), ty);
                    }
                }
                REMOVE_INDEX => {
                    if update_indexes {
                        let t = table.get(os);
                        table_remove_search_index(Table::from_ptr(t), rd::<i64>(a, P_COLUMN_KEY));
                    }
                }
                _ => {}
            }
            c = c.add(SCHEMA_CHANGE_SIZE);
        }
    }
}

/// `apply_post_migration_changes(group, changes, initial_schema,
/// did_reread_schema, handle_backlinks_automatically)`
///
/// # Safety
///
/// `g` points to a live `Group`. `changes` points to a valid `std::vector<SchemaChange>`. `initial_schema` points to a live `Schema`.
unsafe fn apply_post_migration_changes(g: *mut u8, changes: *const u8, initial_schema: *const u8, did_reread: bool, handle_backlinks: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut table = TableHelper::new(g);
        let (mut c, e) = (vbegin(changes) as *const u8, vend(changes) as *const u8);
        while c != e {
            let os = sc_ptr(c, SC_OBJECT);
            let a = sc_ptr(c, SC_A);
            match sc_kind(c) {
                REMOVE_PROPERTY => {
                    if vbegin(initial_schema) != vend(initial_schema) {
                        let target = { let n = sd_of(os.add(OS_NAME)); crate::object_store::schema::schema_find_name_const(initial_schema, n.data, n.size) };
                        if { let n = sd_of(a.add(P_NAME)); crate::object_store::object_schema::property_for_name_const(target, n.data, n.size) }.is_null() {
                            throw_logic_error_formatted(
                                ERR_INVALID_PROPERTY,
                                c"Renamed property '%1.%2' does not exist.",
                                &[p_string(os.add(OS_NAME)), p_string(a.add(P_NAME))],
                            );
                        }
                    }
                    let t = table_for_object_type_mut(g, sd_of(os.add(OS_NAME)));
                    table_remove_column(Table::from_ptr(table_ref_arrow((&raw const t).cast())), rd::<i64>(a, P_COLUMN_KEY));
                }
                CHANGE_PRIMARY_KEY => {
                    let t = table.get(os);
                    set_primary_key(t, a);
                }
                ADD_TABLE => create_table(g, os),
                ADD_INITIAL_PROPERTIES => {
                    if did_reread {
                        add_initial_columns(g, os);
                    }
                }
                ADD_INDEX => {
                    let t = table.get(os);
                    table_add_search_index(Table::from_ptr(t), rd::<i64>(a, P_COLUMN_KEY), INDEX_GENERAL as i32);
                }
                REMOVE_INDEX => {
                    let t = table.get(os);
                    table_remove_search_index(Table::from_ptr(t), rd::<i64>(a, P_COLUMN_KEY));
                }
                CHANGE_TABLE_TYPE => {
                    let t = table.get(os);
                    table_set_table_type(Table::from_ptr(t), *sc_ptr(c, SC_B) as u32, handle_backlinks as u32);
                }
                CHANGE_PROPERTY_TYPE => {
                    let new = sc_ptr(c, SC_B);
                    if rd::<u8>(new, P_IS_PRIMARY) != 0 {
                        let t = table.get(os);
                        set_primary_key(t, new);
                    }
                }
                _ => {}
            }
            c = c.add(SCHEMA_CHANGE_SIZE);
        }
    }
}

/// `throw LogicError(code, util::format(fmt, values...))`: the message is a
/// temporary, destroyed once the exception is built.
///
/// # Safety
///
/// Every pointer in `values` is readable.
unsafe fn throw_logic_error_formatted(code: i32, fmt: &core::ffi::CStr, values: &[Printable]) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let exc = PendingException::new(L::Exception_SIZE);
        let mut mb = [0u64; 4];
        let m = mb.as_mut_ptr() as *mut u8;
        format_into(m, fmt, values);
        {
            let _g = OnDrop(|| std_string_dispose(m));
            let b = s_bytes(m);
            logic_error_c2(exc.ptr(), code, b.len(), b.as_ptr());
        }
        exc.throw((&raw const TI_LOGIC_ERROR).cast(), logic_error_d1)
    }
}

/// # Safety
///
/// `this` points to the constructed exception, not used again.
unsafe extern "C" fn logic_error_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        exception_d2(this)
    }
}

// ---------------------------------------------------------------------------
// apply_schema_changes
// ---------------------------------------------------------------------------

/// `schema_mode_to_string(SchemaMode)`
fn schema_mode_to_string(mode: u8) -> &'static [u8] {
    match mode {
        0 => b"Automatic",
        1 => b"Immutable",
        2 => b"ReadOnly",
        3 => b"SoftResetFile",
        4 => b"HardResetFile",
        5 => b"AdditiveDiscovered",
        6 => b"AdditiveExplicit",
        7 => b"Manual",
        _ => b"",
    }
}

/// `duration_cast<microseconds>(t2 - t1).count()`
fn micros(t1: i64, t2: i64) -> i64 {
    t2.wrapping_sub(t1) / 1000
}

/// `static void ObjectStore::apply_schema_changes(Transaction&, uint64_t
/// schema_version, Schema& target_schema, uint64_t target_schema_version,
/// SchemaMode, std::vector<SchemaChange> const&, bool
/// handle_automatically_backlinks, std::function<void()> migration_function)`
///
/// # Safety
///
/// `tr` points to a live `Transaction` in a write; `target_schema` to a live `Schema`; `changes` to a valid `std::vector<SchemaChange>`; `migration_function` to a live (possibly empty) `std::function`.
#[export_name = "_ZN5realm11ObjectStore20apply_schema_changesERNS_11TransactionEmRNS_6SchemaEmNS_10SchemaModeERKSt6vectorINS_12SchemaChangeESaIS7_EEbSt8functionIFvvEE"]
pub unsafe extern "C-unwind" fn apply_schema_changes(
    tr: *mut u8,
    schema_version: u64,
    target_schema: *mut u8,
    target_schema_version: u64,
    mode: u32,
    changes: *const u8,
    handle_automatically_backlinks: u32,
    migration_function: *const StdFunction,
) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let mode = mode as u8;
        let handle_backlinks = handle_automatically_backlinks as u8 != 0;
        let t1 = steady_clock_now();
        // auto logger = transaction.get_logger(): a copy of the DB's shared_ptr.
        let db = rd::<*const u8>(tr, L::Transaction_db);
        let logger = rd::<*mut u8>(db, L::DB_m_logger);
        let ctrl = rd::<*mut u8>(db, L::DB_m_logger + 8);
        if !ctrl.is_null() {
            crate::db::sp_add_ref(ctrl);
        }
        let _logger_guard = OnDrop(|| {
            if !ctrl.is_null() {
                crate::db::sp_release(ctrl);
            }
        });
        let mode_str = schema_mode_to_string(mode);
        if schema_version == NOT_VERSIONED {
            logger_log(
                logger,
                LEVEL_DEBUG,
                c"Creating schema version %1 in mode '%2'",
                &[p_uint(target_schema_version), p_bytes(mode_str)],
            );
        } else {
            logger_log(
                logger,
                LEVEL_DEBUG,
                c"Migrating from schema version %1 to %2 in mode '%3'",
                &[p_uint(schema_version), p_uint(target_schema_version), p_bytes(mode_str)],
            );
        }
        let n_changes = vlen(changes, SCHEMA_CHANGE_SIZE);
        let _cleanup = OnDrop(|| {
            let t2 = steady_clock_now();
            logger_log(
                logger,
                LEVEL_DEBUG,
                c"Migration did run in %1 us (%2 changes)",
                &[p_int(micros(t1, t2)), p_uint(n_changes as u64)],
            );
        });

        create_metadata_tables(tr);

        if mode == MODE_ADDITIVE_DISCOVERED || mode == MODE_ADDITIVE_EXPLICIT {
            apply_additive_changes(tr, changes, 1);
            set_schema_version(tr, target_schema_version);
            set_schema_keys(tr, target_schema);
            return;
        }

        if schema_version == NOT_VERSIONED {
            if mode != MODE_READ_ONLY {
                apply_changes(tr, changes, Applier::InitialTables);
            }
            set_schema_version(tr, target_schema_version);
            set_schema_keys(tr, target_schema);
            return;
        }

        let call_migration = || {
            logger_log(logger, LEVEL_DEBUG, c"Calling migration function", &[]);
            let t3 = steady_clock_now();
            let f = &*migration_function;
            match f.invoker {
                Some(inv) if !f.manager.is_null() => inv(migration_function),
                _ => throw_bad_function_call(),
            }
            let t4 = steady_clock_now();
            logger_log(logger, LEVEL_DEBUG, c"Migration function did run in %1 us", &[p_int(micros(t3, t4))]);
        };

        if mode == MODE_MANUAL {
            if !(*migration_function).manager.is_null() {
                call_migration();
            }
            let mut sb = [0u64; VECTOR_SIZE / 8];
            let schema = sb.as_mut_ptr() as *mut u8;
            schema_from_group(schema, tr);
            {
                let _gs = OnDrop(|| schema_d1(schema));
                let mut cb = [0u64; VECTOR_SIZE / 8];
                let ch = cb.as_mut_ptr() as *mut u8;
                // compare(target_schema): mode Automatic, no table removals.
                schema_compare(ch, schema, target_schema, 0, 0);
                let _gc = OnDrop(|| vdeallocate(ch));
                verify_no_changes_required(ch);
            }
            group_validate_primary_columns(tr);
            set_schema_keys(tr, target_schema);
            set_schema_version(tr, target_schema_version);
            return;
        }

        if schema_version == target_schema_version {
            apply_non_migration_changes(tr, changes);
            set_schema_keys(tr, target_schema);
            return;
        }

        let mut ob = [0u64; VECTOR_SIZE / 8];
        let old_schema = ob.as_mut_ptr() as *mut u8;
        schema_from_group(old_schema, tr);
        let _gold = OnDrop(|| schema_d1(old_schema));
        apply_changes(tr, changes, Applier::PreMigration);
        if !(*migration_function).manager.is_null() {
            set_schema_keys(tr, target_schema);
            call_migration();
            // The migration function may have changed the schema: re-read it.
            let mut sb = [0u64; VECTOR_SIZE / 8];
            let schema = sb.as_mut_ptr() as *mut u8;
            schema_from_group(schema, tr);
            let _gs = OnDrop(|| schema_d1(schema));
            {
                let mut cb = [0u64; VECTOR_SIZE / 8];
                let ch = cb.as_mut_ptr() as *mut u8;
                schema_compare(ch, schema, target_schema, mode as u32, 0);
                let _gc = OnDrop(|| vdeallocate(ch));
                apply_post_migration_changes(tr, ch, old_schema, true, handle_backlinks);
            }
            group_validate_primary_columns(tr);
        } else {
            // `{}`: an empty Schema, built and destroyed around the call.
            let mut eb = [0u64; VECTOR_SIZE / 8];
            let empty = eb.as_mut_ptr() as *mut u8;
            vinit(empty);
            let _ge = OnDrop(|| schema_d1(empty));
            apply_post_migration_changes(tr, changes, empty, false, handle_backlinks);
        }
        set_schema_version(tr, target_schema_version);
        set_schema_keys(tr, target_schema);
    }
}

// ---------------------------------------------------------------------------
// schema_from_group, set_schema_keys, delete_data_for_object, is_empty
// ---------------------------------------------------------------------------

/// `static Schema ObjectStore::schema_from_group(Group const&)`
///
/// # Safety
///
/// `ret` is storage for a `Schema`. `g` points to a live `Group`.
#[export_name = "_ZN5realm11ObjectStore17schema_from_groupERKNS_5GroupE"]
pub unsafe extern "C-unwind" fn schema_from_group(ret: *mut u8, g: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut vb = [0u64; VECTOR_SIZE / 8];
        let v = vb.as_mut_ptr() as *mut u8;
        vinit(v);
        {
            let guard = OnUnwind(|| vector_destroy::<ObjectSchemaElem>(v));
            schema_reserve(v, group_size(g));
            for_each_table_key(g, |key| {
                let object_type = object_type_for_table_name(group_get_table_name(g, key));
                if object_type.size != 0 {
                    // reserve(group.size()) leaves room for every table.
                    let e = vend(v);
                    if e == vcap(v) {
                        unreachable_realloc();
                    }
                    crate::object_store::object_schema::object_schema_c1_group(e, g, object_type.data, object_type.size, key);
                    wr(v, V_END, e.add(OS_SIZE));
                }
                true
            });
            core::mem::forget(guard);
        }
        // Schema(std::vector<ObjectSchema>): the vector is moved into the
        // by-value parameter, which is destroyed (empty) after the call.
        let mut pb = [0u64; VECTOR_SIZE / 8];
        let param = pb.as_mut_ptr() as *mut u8;
        core::ptr::copy_nonoverlapping(v, param, VECTOR_SIZE);
        vinit(v);
        {
            let _gp = OnDrop(|| vector_destroy::<ObjectSchemaElem>(param));
            schema_from_vec(ret, param);
        }
        vector_destroy::<ObjectSchemaElem>(v);
        ret
    }
}

/// # Safety
///
/// Never called: the path that would call it cannot run.
#[cold]
unsafe fn unreachable_realloc() -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // `vector<ObjectSchema>::_M_realloc_insert` cannot be reached after
        // `reserve(group.size())`.
        core::hint::unreachable_unchecked()
    }
}

/// `static void ObjectStore::set_schema_keys(Group const&, Schema&)`
///
/// # Safety
///
/// `g` points to a live `Group`. `schema` points to a live `Schema`.
#[export_name = "_ZN5realm11ObjectStore15set_schema_keysERKNS_5GroupERNS_6SchemaE"]
pub unsafe extern "C-unwind" fn set_schema_keys(g: *const u8, schema: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (mut os, e) = (vbegin(schema), vend(schema));
        while os != e {
            let table = table_for_object_type_mut(g as *mut u8, sd_of(os.add(OS_NAME)));
            if crate::table_ref::const_table_ref_bool((&raw const table).cast()) {
                wr::<u32>(os, OS_TABLE_KEY, table_key(const_table_ref_arrow((&raw const table).cast())));
                let persisted = os.add(OS_PERSISTED);
                let (mut p, pe) = (vbegin(persisted), vend(persisted));
                while p != pe {
                    let t = const_table_ref_arrow((&raw const table).cast());
                    wr::<i64>(p, P_COLUMN_KEY, table_get_column_key(t, sd_of(p.add(P_NAME))));
                    p = p.add(PROPERTY_SIZE);
                }
            }
            os = os.add(OS_SIZE);
        }
    }
}

/// `static void ObjectStore::delete_data_for_object(Group&, StringData)`
///
/// # Safety
///
/// `g` points to a live `Group`. `object_type` is null with size 0, or `size` readable bytes.
#[export_name = "_ZN5realm11ObjectStore22delete_data_for_objectERNS_5GroupENS_10StringDataE"]
pub unsafe extern "C-unwind" fn delete_data_for_object(g: *mut u8, object_type: StringData) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let table = table_for_object_type_mut(g, object_type);
        if crate::table_ref::const_table_ref_bool((&raw const table).cast()) {
            group_remove_table(g, table_key(table_ref_arrow((&raw const table).cast())));
        }
    }
}

/// `static bool ObjectStore::is_empty(Group const&)`
///
/// # Safety
///
/// `g` points to a live `Group`.
#[export_name = "_ZN5realm11ObjectStore8is_emptyERKNS_5GroupE"]
pub unsafe extern "C-unwind" fn is_empty(g: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut empty = true;
        for_each_table_key(g, |key| {
            let table = group_get_table_by_key(g, key);
            let object_type = sd_bytes(object_type_for_table_name(table_get_name(Table::from_ptr(const_table_ref_arrow((&raw const table).cast())))));
            if object_type.is_empty() || object_type.starts_with(b"__") {
                return true;
            }
            let t = const_table_ref_arrow((&raw const table).cast());
            if rd::<usize>(t, L::Table_m_clusters + L::ClusterTree_m_size) != 0 {
                empty = false;
                return false;
            }
            true
        });
        empty
    }
}

// ---------------------------------------------------------------------------
// rename_property
// ---------------------------------------------------------------------------

/// `static void ObjectStore::rename_property(Group&, Schema& target_schema,
/// StringData object_type, StringData old_name, StringData new_name)`
///
/// # Safety
///
/// `g` points to a live `Group`. `target_schema` points to a live `Schema`; the names are readable byte ranges.
#[export_name = "_ZN5realm11ObjectStore15rename_propertyERNS_5GroupERNS_6SchemaENS_10StringDataES5_S5_"]
pub unsafe extern "C-unwind" fn rename_property(g: *mut u8, target_schema: *mut u8, object_type: StringData, old_name: StringData, new_name: StringData) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let table = table_for_object_type_mut(g, object_type);
        let sdp = |s: StringData| -> Printable {
            let mut p = core::mem::MaybeUninit::<Printable>::uninit();
            crate::to_string::printable_ctor_c1(p.as_mut_ptr().cast(), s.data, s.size);
            p.assume_init()
        };
        if !crate::table_ref::const_table_ref_bool((&raw const table).cast()) {
            throw_logic_error_formatted(
                ERR_NO_SUCH_TABLE,
                c"Cannot rename properties for type '%1' because it does not exist.",
                &[sdp(object_type)],
            );
        }
        let target = crate::object_store::schema::schema_find_name(target_schema, object_type.data, object_type.size);
        if target == vend(target_schema) {
            throw_logic_error_formatted(
                ERR_NO_SUCH_TABLE,
                c"Cannot rename properties for type '%1' because it has been removed from the Realm.",
                &[sdp(object_type)],
            );
        }
        if !crate::object_store::object_schema::property_for_name(target, old_name.data, old_name.size).is_null() {
            throw_logic_error_formatted(
                ERR_ILLEGAL_OPERATION,
                c"Cannot rename property '%1.%2' to '%3' because the source property still exists.",
                &[sdp(object_type), sdp(old_name), sdp(new_name)],
            );
        }
        let mut osb = [0u64; OS_SIZE / 8];
        let table_os = osb.as_mut_ptr() as *mut u8;
        crate::object_store::object_schema::object_schema_c1_group(table_os, g, object_type.data, object_type.size, table_key(table_ref_arrow((&raw const table).cast())));
        let _gos = OnDrop(|| object_schema_d1(table_os));
        let old_property = crate::object_store::object_schema::property_for_name(table_os, old_name.data, old_name.size);
        if old_property.is_null() {
            throw_logic_error_formatted(
                ERR_INVALID_PROPERTY,
                c"Cannot rename property '%1.%2' because it does not exist.",
                &[sdp(object_type), sdp(old_name)],
            );
        }
        let new_property = crate::object_store::object_schema::property_for_name(table_os, new_name.data, new_name.size);
        if new_property.is_null() {
            // Renaming to an intermediate property of a multi-version migration.
            table_rename_column(Table::from_ptr(table_ref_arrow((&raw const table).cast())), rd::<i64>(old_property, P_COLUMN_KEY), new_name);
            return;
        }
        let (ot, nt) = (prop_type(old_property), prop_type(new_property));
        if !pt_eq(ot, nt) || s_bytes(old_property.add(P_OBJECT_TYPE)) != s_bytes(new_property.add(P_OBJECT_TYPE)) {
            let mut nb = [0u64; 4];
            let nts = nb.as_mut_ptr() as *mut u8;
            type_string(nts, new_property);
            let _gn = OnDrop(|| std_string_dispose(nts));
            let mut ob = [0u64; 4];
            let ots = ob.as_mut_ptr() as *mut u8;
            type_string(ots, old_property);
            let _go = OnDrop(|| std_string_dispose(ots));
            throw_logic_error_formatted(
                ERR_ILLEGAL_OPERATION,
                c"Cannot rename property '%1.%2' to '%3' because it would change from type '%4' to '%5'.",
                &[sdp(object_type), sdp(old_name), sdp(new_name), p_string(ots), p_string(nts)],
            );
        }
        if is_nullable(ot) && !is_nullable(nt) {
            throw_logic_error_formatted(
                ERR_ILLEGAL_OPERATION,
                c"Cannot rename property '%1.%2' to '%3' because it would change from optional to required.",
                &[sdp(object_type), sdp(old_name), sdp(new_name)],
            );
        }
        table_remove_column(Table::from_ptr(table_ref_arrow((&raw const table).cast())), rd::<i64>(new_property, P_COLUMN_KEY));
        table_rename_column(Table::from_ptr(table_ref_arrow((&raw const table).cast())), rd::<i64>(old_property, P_COLUMN_KEY), new_name);
        let prop = crate::object_store::object_schema::property_for_name(target, new_name.data, new_name.size);
        if !prop.is_null() {
            wr::<i64>(prop, P_COLUMN_KEY, rd::<i64>(old_property, P_COLUMN_KEY));
        }
        if is_nullable(nt) && !is_nullable(ot) {
            let mut slot = core::mem::MaybeUninit::uninit();
            let p = PropertyCopy::new(&mut slot, new_property);
            wr::<i64>(p.ptr(), P_COLUMN_KEY, rd::<i64>(old_property, P_COLUMN_KEY));
            // make_property_optional(*table, prop) takes another copy.
            let mut slot2 = core::mem::MaybeUninit::uninit();
            let p2 = PropertyCopy::new(&mut slot2, p.ptr());
            make_property_optional(table_ref_deref((&raw const table).cast()), p2.ptr());
        }
    }
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `InvalidSchemaVersionException(old_version, new_version, must_exactly_equal)`
///
/// # Safety
///
/// `this` is storage for an `InvalidSchemaVersionException`.
unsafe fn invalid_schema_version_ctor(this: *mut u8, old_version: u64, new_version: u64, must_exactly_equal: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let fmt = if must_exactly_equal {
            c"Provided schema version %1 does not equal last set version %2."
        } else {
            c"Provided schema version %1 is less than last set version %2."
        };
        let mut mb = [0u64; 4];
        let m = mb.as_mut_ptr() as *mut u8;
        format_into(m, fmt, &[p_uint(new_version), p_uint(old_version)]);
        {
            let _g = OnDrop(|| std_string_dispose(m));
            let b = s_bytes(m);
            logic_error_c2(this, ERR_INVALID_SCHEMA_VERSION, b.len(), b.as_ptr());
        }
        wr(this, 0, crate::exceptions::InvalidSchemaVersionException::VTABLE.as_ptr().cast::<u8>().add(16));
        wr::<u64>(this, L::Exception_SIZE, old_version);
        wr::<u64>(this, L::Exception_SIZE + 8, new_version);
    }
}

/// # Safety
///
/// `this` is storage for an `InvalidSchemaVersionException`.
#[export_name = "_ZN5realm29InvalidSchemaVersionExceptionC2Emmb"]
pub unsafe extern "C-unwind" fn invalid_schema_version_c2(this: *mut u8, old_version: u64, new_version: u64, must_exactly_equal: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        invalid_schema_version_ctor(this, old_version, new_version, must_exactly_equal as u8 != 0)
    }
}
/// # Safety
///
/// `this` is storage for an `InvalidSchemaVersionException`.
#[export_name = "_ZN5realm29InvalidSchemaVersionExceptionC1Emmb"]
pub unsafe extern "C-unwind" fn invalid_schema_version_c1(this: *mut u8, old_version: u64, new_version: u64, must_exactly_equal: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        invalid_schema_version_ctor(this, old_version, new_version, must_exactly_equal as u8 != 0)
    }
}

/// `append_errors(message, errors)`
///
/// # Safety
///
/// `message` points to a live `std::string`; `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
unsafe fn append_errors(message: *mut u8, errors: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let (mut e, end) = (vbegin(errors) as *const u8, vend(errors) as *const u8);
        while e != end {
            s_append(message, b"\n- ");
            s_append(message, s_bytes(e));
            e = e.add(STR);
        }
    }
}

/// The schema exceptions' constructors: `LogicError(code, [&] { message =
/// header; append_errors; (append_line) ; return message; }())`, then the
/// vtable.
///
/// # Safety
///
/// `this` is storage for the exception class whose vtable is `vt`. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
unsafe fn schema_exception_ctor(this: *mut u8, errors: *const u8, code: i32, header: &[u8], dev_mode_line: bool, vt: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut mb = [0u64; 4];
        let m = mb.as_mut_ptr() as *mut u8;
        std_string_from_bytes(m, header);
        {
            let _g = OnDrop(|| std_string_dispose(m));
            append_errors(m, errors);
            if dev_mode_line {
                s_append(m, b"\n");
                s_append(m, DEVELOPMENT_MODE_MSG);
            }
            let b = s_bytes(m);
            logic_error_c2(this, code, b.len(), b.as_ptr());
        }
        wr(this, 0, vt.add(16));
    }
}

/// # Safety
///
/// `this` is storage for a `SchemaValidationException`. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
unsafe fn schema_validation_ctor(this: *mut u8, errors: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_exception_ctor(
            this,
            errors,
            ERR_SCHEMA_VALIDATION_FAILED,
            b"Schema validation failed due to the following errors:",
            false,
            crate::exceptions::SchemaValidationException::VTABLE.as_ptr().cast(),
        )
    }
}
/// # Safety
///
/// `this` is storage for a `SchemaMismatchException`. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
unsafe fn schema_mismatch_ctor(this: *mut u8, errors: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_exception_ctor(
            this,
            errors,
            ERR_SCHEMA_MISMATCH,
            b"Migration is required due to the following errors:",
            false,
            crate::exceptions::SchemaMismatchException::VTABLE.as_ptr().cast(),
        )
    }
}
/// # Safety
///
/// `this` is storage for an `InvalidReadOnlySchemaChangeException`. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
unsafe fn read_only_ctor(this: *mut u8, errors: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_exception_ctor(
            this,
            errors,
            ERR_INVALID_SCHEMA_CHANGE,
            b"The following changes cannot be made in read-only schema mode:",
            false,
            crate::exceptions::InvalidReadOnlySchemaChangeException::VTABLE.as_ptr().cast(),
        )
    }
}
/// # Safety
///
/// `this` is storage for an `InvalidAdditiveSchemaChangeException`. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
unsafe fn additive_ctor(this: *mut u8, errors: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_exception_ctor(
            this,
            errors,
            ERR_INVALID_SCHEMA_CHANGE,
            b"The following changes cannot be made in additive-only schema mode:",
            true,
            crate::exceptions::InvalidAdditiveSchemaChangeException::VTABLE.as_ptr().cast(),
        )
    }
}
/// # Safety
///
/// `this` is storage for an `InvalidExternalSchemaChangeException`. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
unsafe fn external_ctor(this: *mut u8, errors: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        schema_exception_ctor(
            this,
            errors,
            ERR_INVALID_SCHEMA_CHANGE,
            b"Unsupported schema changes were made by another client or process:",
            true,
            crate::exceptions::InvalidExternalSchemaChangeException::VTABLE.as_ptr().cast(),
        )
    }
}

macro_rules! schema_exception_exports {
    ($c1:literal, $c2:literal, $ctor:ident) => {
        const _: () = {
            /// # Safety
            ///
            /// `this` is storage for the exception class. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
            #[export_name = $c1]
            pub unsafe extern "C-unwind" fn c1(this: *mut u8, errors: *const u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    $ctor(this, errors)
                }
            }
            /// # Safety
            ///
            /// `this` is storage for the exception class. `errors` points to a valid `std::vector<ObjectSchemaValidationException>`.
            #[export_name = $c2]
            pub unsafe extern "C-unwind" fn c2(this: *mut u8, errors: *const u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    $ctor(this, errors)
                }
            }
        };
    };
}

schema_exception_exports!(
    "_ZN5realm25SchemaValidationExceptionC1ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    "_ZN5realm25SchemaValidationExceptionC2ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    schema_validation_ctor
);
schema_exception_exports!(
    "_ZN5realm23SchemaMismatchExceptionC1ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    "_ZN5realm23SchemaMismatchExceptionC2ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    schema_mismatch_ctor
);
schema_exception_exports!(
    "_ZN5realm36InvalidReadOnlySchemaChangeExceptionC1ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    "_ZN5realm36InvalidReadOnlySchemaChangeExceptionC2ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    read_only_ctor
);
schema_exception_exports!(
    "_ZN5realm36InvalidAdditiveSchemaChangeExceptionC1ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    "_ZN5realm36InvalidAdditiveSchemaChangeExceptionC2ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    additive_ctor
);
schema_exception_exports!(
    "_ZN5realm36InvalidExternalSchemaChangeExceptionC1ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    "_ZN5realm36InvalidExternalSchemaChangeExceptionC2ERKSt6vectorINS_31ObjectSchemaValidationExceptionESaIS2_EE",
    external_ctor
);
