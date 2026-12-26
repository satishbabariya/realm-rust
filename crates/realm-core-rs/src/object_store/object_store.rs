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

use super::object_schema::{property_destroy, type_string};
use super::schema::*;
use crate::cxx::PendingException;
use crate::db::{format_into, logger_log, p_bytes, p_int, p_string, p_uint, Printable, LEVEL_DEBUG};
use crate::exceptions::{exception_d2, logic_error_c2};
use crate::serializer::{s_append, s_bytes, throw_stale_accessor};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::null;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringData {
    pub(crate) data: *const u8,
    pub(crate) size: usize,
}
const _: () = assert!(core::mem::size_of::<StringData>() == L::StringData_SIZE);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableRef {
    pub(crate) table: *mut u8,
    pub(crate) version: u64,
}
const _: () = assert!(core::mem::size_of::<TableRef>() == L::TableRef_SIZE);
impl TableRef {
    const NULL: TableRef = TableRef { table: core::ptr::null_mut(), version: 0 };
}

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

#[repr(C)]
#[derive(Clone, Copy)]
struct MemRef {
    addr: *mut u8,
    r#ref: usize,
}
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
    #[link_name = "_ZN5realm5Group12do_get_tableENS_10StringDataE"]
    fn group_do_get_table_by_name(g: *mut u8, name: StringData) -> *mut u8;
    #[link_name = "_ZN5realm5Group12do_get_tableEm"]
    fn group_do_get_table(g: *mut u8, ndx: usize) -> *mut u8;
    #[link_name = "_ZN5realm5Group12do_add_tableENS_10StringDataENS_5Table4TypeEb"]
    fn group_do_add_table(g: *mut u8, name: StringData, table_type: i32, do_repl: u32) -> *mut u8;
    #[link_name = "_ZN5realm5Group26add_table_with_primary_keyENS_10StringDataENS_8DataTypeES1_bNS_5Table4TypeE"]
    fn group_add_table_with_primary_key(g: *mut u8, name: StringData, pk_type: i32, pk_name: StringData, nullable: u32, table_type: i32) -> TableRef;
    #[link_name = "_ZNK5realm5Group15key2ndx_checkedENS_8TableKeyE"]
    fn group_key2ndx_checked(g: *const u8, key: u32) -> usize;
    #[link_name = "_ZN5realm5Group12remove_tableENS_8TableKeyE"]
    fn group_remove_table(g: *mut u8, key: u32);
    #[link_name = "_ZNK5realm5Group4sizeEv"]
    fn group_size(g: *const u8) -> usize;
    #[link_name = "_ZN5realm5Group24validate_primary_columnsEv"]
    fn group_validate_primary_columns(g: *mut u8);
    #[link_name = "_ZN5realm9Allocator20get_instance_versionEv"]
    fn allocator_get_instance_version(alloc: *mut u8) -> u64;
    #[link_name = "_ZNK5realm16ArrayStringShort10find_firstENS_10StringDataEmm"]
    fn ass_find_first(a: *const u8, value: StringData, begin: usize, end: usize) -> usize;
    #[link_name = "_ZN5realm16TableKeyIteratordeEv"]
    fn table_key_iterator_deref(it: *mut u8) -> u32;
    #[link_name = "_ZN5realm16TableKeyIteratorppEv"]
    fn table_key_iterator_inc(it: *mut u8) -> *mut u8;

    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn table_ref_deref(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_table_ref_arrow(r: *const TableRef) -> *mut u8;

    #[link_name = "_ZN5realm5Table10add_columnENS_8DataTypeENS_10StringDataEbSt8optionalINS_14CollectionTypeEES1_"]
    fn table_add_column(t: *mut u8, ty: i32, name: StringData, nullable: u32, collection: OptCollectionType, key_type: i32) -> i64;
    #[link_name = "_ZN5realm5Table10add_columnERS0_NS_10StringDataESt8optionalINS_14CollectionTypeEENS_8DataTypeE"]
    fn table_add_link_column(t: *mut u8, target: *mut u8, name: StringData, collection: OptCollectionType, key_type: i32) -> i64;
    #[link_name = "_ZN5realm5Table16add_search_indexENS_6ColKeyENS_9IndexTypeE"]
    fn table_add_search_index(t: *mut u8, col: i64, ty: i32);
    #[link_name = "_ZN5realm5Table19remove_search_indexENS_6ColKeyE"]
    fn table_remove_search_index(t: *mut u8, col: i64);
    #[link_name = "_ZN5realm5Table13remove_columnENS_6ColKeyE"]
    fn table_remove_column(t: *mut u8, col: i64);
    #[link_name = "_ZN5realm5Table15set_nullabilityENS_6ColKeyEbb"]
    fn table_set_nullability(t: *mut u8, col: i64, nullable: u32, throw_on_null: u32) -> i64;
    #[link_name = "_ZN5realm5Table22set_primary_key_columnENS_6ColKeyE"]
    fn table_set_primary_key_column(t: *mut u8, col: i64);
    #[link_name = "_ZN5realm5Table14set_table_typeENS0_4TypeEb"]
    fn table_set_table_type(t: *mut u8, ty: u32, handle_backlinks: u32);
    #[link_name = "_ZN5realm5Table13rename_columnENS_6ColKeyENS_10StringDataE"]
    fn table_rename_column(t: *mut u8, col: i64, name: StringData);
    #[link_name = "_ZNK5realm5Table14get_column_keyENS_10StringDataE"]
    fn table_get_column_key(t: *const u8, name: StringData) -> i64;
    #[link_name = "_ZNK5realm5Table8get_nameEv"]
    fn table_get_name(t: *const u8) -> StringData;
    #[link_name = "_ZN5realm5Table13create_objectENS_6ObjKeyERKNS_11FieldValuesE"]
    fn table_create_object(ret: *mut ObjBuf, t: *mut u8, key: i64, values: *const u8) -> *mut ObjBuf;

    #[link_name = "_ZNK5realm11ClusterTree3getEmRNS_6ObjKeyE"]
    fn cluster_tree_get_ndx(ret: *mut State, tree: *const u8, ndx: usize, k: *mut i64) -> *mut State;
    #[link_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
    fn cluster_tree_get_table_ref(tree: *const u8) -> TableRef;
    #[link_name = "_ZN5realm3ObjC1ENS_8TableRefENS_6MemRefENS_6ObjKeyEm"]
    fn obj_ctor(this: *mut ObjBuf, t: TableRef, mem: MemRef, key: i64, row: usize);
    #[link_name = "_ZNK5realm3Obj14get_column_keyENS_10StringDataE"]
    fn obj_get_column_key(o: *const ObjBuf, name: StringData) -> i64;
    #[link_name = "_ZNK5realm3Obj3getIlEET_NS_6ColKeyE"]
    fn obj_get_int(o: *const ObjBuf, col: i64) -> i64;
    #[link_name = "_ZN5realm3Obj3setIlEERS0_NS_6ColKeyET_b"]
    fn obj_set_int(o: *mut ObjBuf, col: i64, v: i64, is_default: u32) -> *mut ObjBuf;

    #[link_name = "_ZN5realm12ObjectSchemaC1ERKNS_5GroupENS_10StringDataENS_8TableKeyE"]
    fn object_schema_from_group(this: *mut u8, g: *const u8, name: StringData, key: u32);
    #[link_name = "_ZN5realm12ObjectSchemaD1Ev"]
    fn object_schema_d1(this: *mut u8);
    #[link_name = "_ZN5realm12ObjectSchema17property_for_nameENS_10StringDataE"]
    fn os_property_for_name(os: *mut u8, name: StringData) -> *mut u8;
    #[link_name = "_ZNK5realm12ObjectSchema17property_for_nameENS_10StringDataE"]
    fn os_property_for_name_const(os: *const u8, name: StringData) -> *const u8;
    #[link_name = "_ZN5realm6SchemaC1ESt6vectorINS_12ObjectSchemaESaIS2_EE"]
    fn schema_from_vec(this: *mut u8, v: *mut u8);
    #[link_name = "_ZN5realm6SchemaD1Ev"]
    fn schema_d1(this: *mut u8);
    #[link_name = "_ZNK5realm6Schema7compareERKS0_NS_10SchemaModeEb"]
    fn schema_compare(ret: *mut u8, this: *const u8, target: *const u8, mode: u32, include_table_removals: u32);
    #[link_name = "_ZN5realm6Schema4findENS_10StringDataE"]
    fn schema_find(this: *mut u8, name: StringData) -> *mut u8;
    #[link_name = "_ZNK5realm6Schema4findENS_10StringDataE"]
    fn schema_find_const(this: *const u8, name: StringData) -> *const u8;
    #[link_name = "_ZN5realmlsERSoNS_12ObjectSchema10ObjectTypeE"]
    fn object_type_print(os: *mut u8, ty: u32) -> *mut u8;

    #[link_name = "_ZNSt6chrono3_V212steady_clock3nowEv"]
    fn steady_clock_now() -> i64;
    #[link_name = "_ZSt25__throw_bad_function_callv"]
    fn throw_bad_function_call() -> !;
    #[link_name = "_ZN5realm4util9PrintableC1ENS_10StringDataE"]
    fn printable_from_string_data(this: *mut Printable, s: StringData);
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
unsafe fn sd(s: &[u8]) -> StringData {
    StringData { data: s.as_ptr(), size: s.len() }
}
#[inline]
unsafe fn sd_of(s: *const u8) -> StringData {
    sd(s_bytes(s))
}
#[inline]
unsafe fn sd_bytes<'a>(s: StringData) -> &'a [u8] {
    if s.size == 0 {
        &[]
    } else {
        core::slice::from_raw_parts(s.data, s.size)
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
#[inline]
unsafe fn check_attached(g: *const u8) {
    if !rd::<bool>(g, L::Group_m_attached) {
        throw_stale_accessor();
    }
}

#[inline]
unsafe fn table_ref_of(t: *mut u8) -> TableRef {
    TableRef { table: t, version: if t.is_null() { 0 } else { allocator_get_instance_version(t) } }
}

/// `TableRef Group::get_table(StringData)` (inline).
unsafe fn group_get_table_by_name(g: *mut u8, name: StringData) -> TableRef {
    check_attached(g);
    table_ref_of(group_do_get_table_by_name(g, name))
}

/// `TableRef Group::get_or_add_table(StringData, Table::Type)` (inline).
unsafe fn group_get_or_add_table(g: *mut u8, name: StringData, table_type: i32) -> TableRef {
    check_attached(g);
    let mut t = group_do_get_table_by_name(g, name);
    if t.is_null() {
        t = group_do_add_table(g, name, table_type, 1);
    }
    TableRef { table: t, version: allocator_get_instance_version(t) }
}

/// `TableRef Group::add_table(StringData, Table::Type)` (inline): the name
/// must not be in use.
unsafe fn group_add_table(g: *mut u8, name: StringData, table_type: i32) -> TableRef {
    check_attached(g);
    if ass_find_first(g.add(L::Group_m_table_names), name, 0, usize::MAX) != usize::MAX {
        crate::group::throw_table_name_in_use();
    }
    let t = group_do_add_table(g, name, table_type, 1);
    TableRef { table: t, version: allocator_get_instance_version(t) }
}

/// `ConstTableRef Group::get_table(TableKey) const` (inline).
unsafe fn group_get_table_by_key(g: *const u8, key: u32) -> TableRef {
    check_attached(g);
    let ndx = group_key2ndx_checked(g, key);
    table_ref_of(group_do_get_table(g as *mut u8, ndx))
}

/// `StringData Group::get_table_name(TableKey) const` (inline).
unsafe fn group_get_table_name(g: *const u8, key: u32) -> StringData {
    let ndx = group_key2ndx_checked(g, key);
    let s = crate::array_string_short::get(g.add(L::Group_m_table_names), ndx);
    StringData { data: s.data, size: s.size }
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
unsafe fn for_each_table_key(g: *const u8, mut f: impl FnMut(u32) -> bool) {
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

#[inline]
unsafe fn table_key(t: *const u8) -> u32 {
    rd::<u32>(t, L::Table_m_key)
}

/// `Table::get_object(size_t ndx)` (inline): `m_clusters.get(ndx, key)`.
unsafe fn table_get_object_at(ret: *mut ObjBuf, t: *const u8, ndx: usize) {
    let tree = t.add(L::Table_m_clusters);
    let mut k: i64 = NULL_OBJ_KEY;
    let mut st = State { split_key: 0, mem_addr: core::ptr::null_mut(), mem_ref: 0, index: 0 };
    cluster_tree_get_ndx(&mut st, tree, ndx, &mut k);
    let index = st.index;
    let tr = cluster_tree_get_table_ref(tree);
    obj_ctor(ret, tr, MemRef { addr: st.mem_addr, r#ref: st.mem_ref }, k, index);
}

// ---------------------------------------------------------------------------
// Property
// ---------------------------------------------------------------------------

/// `Property(const Property&) = default`: member by member; a throw destroys
/// the strings already copied.
unsafe fn property_copy(dst: *mut u8, src: *const u8) {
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

#[export_name = "_ZN5realm8PropertyC2ERKS0_"]
pub unsafe extern "C-unwind" fn property_c2(dst: *mut u8, src: *const u8) {
    property_copy(dst, src)
}
#[export_name = "_ZN5realm8PropertyC1ERKS0_"]
pub unsafe extern "C-unwind" fn property_c1(dst: *mut u8, src: *const u8) {
    property_copy(dst, src)
}

/// A by-value `Property` argument: copied in place, destroyed with the scope.
#[allow(dead_code)]
struct PropertyCopy([u64; PROPERTY_SIZE / 8]);
impl PropertyCopy {
    /// Copy-constructs `src` into `slot` and returns its guard.
    unsafe fn new(slot: &mut core::mem::MaybeUninit<PropertyCopy>, src: *const u8) -> PropertyGuard {
        let p = slot.as_mut_ptr() as *mut u8;
        property_copy(p, src);
        PropertyGuard(p)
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
        unsafe { property_destroy(self.0) }
    }
}

// ---------------------------------------------------------------------------
// anonymous-namespace helpers
// ---------------------------------------------------------------------------

/// `create_metadata_tables(group)`
unsafe fn create_metadata_tables(g: *mut u8) {
    let meta = group_get_or_add_table(g, sd(METADATA_TABLE), TABLE_TOP_LEVEL);
    let t = table_ref_arrow(&meta);
    if rd::<usize>(t, L::Table_m_spec + L::Spec_m_num_public_columns) == 0 {
        let t = table_ref_arrow(&meta);
        table_add_column(t, TYPE_INT, sd(VERSION_COLUMN), 0, NO_COLLECTION, TYPE_STRING);
        let t = table_ref_arrow(&meta);
        // create_object(ObjKey(), FieldValues{}): an empty vector, freed if
        // it ever held storage.
        let values = [0u64; 3];
        let mut obj = core::mem::MaybeUninit::<ObjBuf>::uninit();
        table_create_object(obj.as_mut_ptr(), t, NULL_OBJ_KEY, values.as_ptr().cast());
        let col = obj_get_column_key(obj.as_ptr(), sd(VERSION_COLUMN));
        obj_set_int(obj.as_mut_ptr(), col, NOT_VERSIONED as i64, 0);
    }
}

/// `set_schema_version(group, version)` (the file-local one)
unsafe fn set_version(g: *mut u8, version: u64) {
    let t = group_get_table_by_name(g, sd(METADATA_TABLE));
    let tp = table_ref_arrow(&t);
    let mut obj = core::mem::MaybeUninit::<ObjBuf>::uninit();
    table_get_object_at(obj.as_mut_ptr(), tp, 0);
    let col = obj_get_column_key(obj.as_ptr(), sd(VERSION_COLUMN));
    obj_set_int(obj.as_mut_ptr(), col, version as i64, 0);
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
        // REALM_COMPILER_HINT_UNREACHABLE
        _ => unsafe { core::hint::unreachable_unchecked() },
    }
}

/// `process_collection(property)`
unsafe fn process_collection(p: *const u8) -> OptCollectionType {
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

/// `add_column(group, table, property)`
unsafe fn add_column(g: *mut u8, table: *mut u8, p: *const u8) -> i64 {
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
        let target = table_ref_deref(&link_table);
        table_add_link_column(table, target, sd_of(p.add(P_NAME)), collection, TYPE_STRING)
    } else {
        let key = table_add_column(table, to_core_type(t), sd_of(p.add(P_NAME)), is_nullable(t) as u32, collection, TYPE_STRING);
        if requires_index(p) {
            table_add_search_index(table, key, INDEX_GENERAL as i32);
        } else if requires_fulltext_index(p) {
            table_add_search_index(table, key, INDEX_FULLTEXT as i32);
        }
        key
    }
}

/// `replace_column(group, table, old_property, new_property)`
unsafe fn replace_column(g: *mut u8, table: *mut u8, old: *const u8, new: *const u8) {
    table_remove_column(table, rd::<i64>(old, P_COLUMN_KEY));
    add_column(g, table, new);
}

/// `create_table(group, object_schema)`
unsafe fn create_table(g: *mut u8, os: *const u8) {
    let mut name = [0u64; 4];
    let n = name.as_mut_ptr() as *mut u8;
    table_name_into(n, sd_of(os.add(OS_NAME)));
    let _g = OnDrop(|| std_string_dispose(n));
    let existing = group_get_table_by_name(g, sd_of(n));
    if crate::table_ref::const_table_ref_bool((&raw const existing).cast()) {
        return;
    }
    let pk = os_property_for_name_const(os, sd_of(os.add(OS_PRIMARY_KEY)));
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

/// `add_initial_columns(group, object_schema)`
unsafe fn add_initial_columns(g: *mut u8, os: *const u8) {
    let mut name = [0u64; 4];
    let n = name.as_mut_ptr() as *mut u8;
    table_name_into(n, sd_of(os.add(OS_NAME)));
    let _g = OnDrop(|| std_string_dispose(n));
    let table = group_get_table_by_name(g, sd_of(n));
    let persisted = os.add(OS_PERSISTED);
    let (mut p, e) = (vbegin(persisted) as *const u8, vend(persisted) as *const u8);
    while p != e {
        add_column(g, table_ref_deref(&table), p);
        p = p.add(PROPERTY_SIZE);
    }
}

/// `make_property_optional(table, Property property)` on the copy `p`.
unsafe fn make_property_optional(table: *mut u8, p: *mut u8) {
    wr::<u16>(p, P_TYPE, prop_type(p) | PT_NULLABLE);
    let col = table_set_nullability(table, rd::<i64>(p, P_COLUMN_KEY), 1, 0);
    wr::<i64>(p, P_COLUMN_KEY, col);
}

/// `make_property_required(group, table, Property property)` on the copy `p`.
unsafe fn make_property_required(g: *mut u8, table: *mut u8, p: *mut u8) {
    wr::<u16>(p, P_TYPE, prop_type(p) & !PT_NULLABLE);
    table_remove_column(table, rd::<i64>(p, P_COLUMN_KEY));
    let col = add_column(g, table, p);
    wr::<i64>(p, P_COLUMN_KEY, col);
}

/// `add_search_index(table, Property property, type)` on the copy `p`.
unsafe fn add_search_index(table: *mut u8, p: *const u8, ty: i32) {
    let col = table_get_column_key(table, sd_of(p.add(P_NAME)));
    table_add_search_index(table, col, ty);
}

/// `remove_search_index(table, Property property)` on the copy `p`.
unsafe fn remove_search_index(table: *mut u8, p: *const u8) {
    let col = table_get_column_key(table, sd_of(p.add(P_NAME)));
    table_remove_search_index(table, col);
}

/// `set_primary_key(table, property)`
unsafe fn set_primary_key(table: *mut u8, p: *const u8) {
    let mut col = NULL_COL_KEY;
    if !p.is_null() {
        col = table_get_column_key(table, sd_of(p.add(P_NAME)));
    }
    table_set_primary_key_column(table, col);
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
    unsafe fn get(&mut self, os: *const u8) -> *mut u8 {
        if os != self.current {
            self.table = table_for_object_type_mut(self.group, sd_of(os.add(OS_NAME)));
            self.current = os;
        }
        table_ref_deref(&self.table)
    }
}

// ---------------------------------------------------------------------------
// ObjectStore: versions and names
// ---------------------------------------------------------------------------

/// `static void ObjectStore::set_schema_version(Group&, uint64_t)`
#[export_name = "_ZN5realm11ObjectStore18set_schema_versionERNS_5GroupEm"]
pub unsafe extern "C-unwind" fn set_schema_version(g: *mut u8, version: u64) {
    create_metadata_tables(g);
    set_version(g, version);
}

/// `static uint64_t ObjectStore::get_schema_version(Group const&)`
#[export_name = "_ZN5realm11ObjectStore18get_schema_versionERKNS_5GroupE"]
pub unsafe extern "C-unwind" fn get_schema_version(g: *const u8) -> u64 {
    let t = group_get_table_by_name(g as *mut u8, sd(METADATA_TABLE));
    if !crate::table_ref::const_table_ref_bool((&raw const t).cast()) {
        return NOT_VERSIONED;
    }
    let tp = const_table_ref_arrow(&t);
    if rd::<usize>(tp, L::Table_m_spec + L::Spec_m_num_public_columns) == 0 {
        return NOT_VERSIONED;
    }
    let tp = const_table_ref_arrow(&t);
    let mut obj = core::mem::MaybeUninit::<ObjBuf>::uninit();
    table_get_object_at(obj.as_mut_ptr(), tp, 0);
    let col = obj_get_column_key(obj.as_ptr(), sd(VERSION_COLUMN));
    obj_get_int(obj.as_ptr(), col) as u64
}

/// `static StringData ObjectStore::object_type_for_table_name(StringData)`
#[export_name = "_ZN5realm11ObjectStore26object_type_for_table_nameENS_10StringDataE"]
pub unsafe extern "C-unwind" fn object_type_for_table_name(name: StringData) -> StringData {
    let b = sd_bytes(name);
    if b.starts_with(OBJECT_TABLE_PREFIX) {
        return StringData { data: name.data.add(OBJECT_TABLE_PREFIX.len()), size: name.size - OBJECT_TABLE_PREFIX.len() };
    }
    StringData { data: null(), size: 0 }
}

/// `std::string(c_object_table_prefix) + std::string(object_type)` into the
/// uninitialized `ret`: the right operand is built first; `operator+(string&&,
/// string&&)` inserts into the right operand when only it has the room, and
/// otherwise appends to the left one (growing it through `_M_mutate`). The
/// result is moved out and both temporaries are destroyed.
unsafe fn table_name_into(ret: *mut u8, object_type: StringData) {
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

/// `static std::string ObjectStore::table_name_for_object_type(StringData)`
#[export_name = "_ZN5realm11ObjectStore26table_name_for_object_typeB5cxx11ENS_10StringDataE"]
pub unsafe extern "C-unwind" fn table_name_for_object_type(ret: *mut u8, object_type: StringData) -> *mut u8 {
    table_name_into(ret, object_type);
    ret
}

unsafe fn table_for_object_type_mut(g: *mut u8, object_type: StringData) -> TableRef {
    let mut name = [0u64; 4];
    let n = name.as_mut_ptr() as *mut u8;
    table_name_into(n, object_type);
    let _g = OnDrop(|| std_string_dispose(n));
    group_get_table_by_name(g, sd_of(n))
}

/// `static TableRef ObjectStore::table_for_object_type(Group&, StringData)`
#[export_name = "_ZN5realm11ObjectStore21table_for_object_typeERNS_5GroupENS_10StringDataE"]
pub unsafe extern "C-unwind" fn table_for_object_type(g: *mut u8, object_type: StringData) -> TableRef {
    table_for_object_type_mut(g, object_type)
}

/// `static ConstTableRef ObjectStore::table_for_object_type(Group const&, StringData)`
#[export_name = "_ZN5realm11ObjectStore21table_for_object_typeERKNS_5GroupENS_10StringDataE"]
pub unsafe extern "C-unwind" fn table_for_object_type_const(g: *const u8, object_type: StringData) -> TableRef {
    table_for_object_type_mut(g as *mut u8, object_type)
}

// ---------------------------------------------------------------------------
// SchemaDifferenceExplainer and the verifiers
// ---------------------------------------------------------------------------

/// `errors.emplace_back(fmt, args...)`: formatted straight into the new
/// element, after any reallocation.
unsafe fn emplace(errors: *mut u8, fmt: &core::ffi::CStr, values: &[Printable]) {
    vector_push(errors, STR, &[0], usize::MAX / 2 / STR, c"vector::_M_realloc_insert", &mut |p| format_into(p, fmt, values));
}

#[inline]
unsafe fn sc_kind(c: *const u8) -> u32 {
    rd::<u32>(c, 0)
}
#[inline]
unsafe fn sc_ptr(c: *const u8, off: usize) -> *const u8 {
    rd::<*const u8>(c, off)
}
#[inline]
unsafe fn obj_name(c: *const u8) -> Printable {
    p_string(sc_ptr(c, SC_OBJECT).add(OS_NAME))
}
#[inline]
unsafe fn prop_name(p: *const u8) -> Printable {
    p_string(p.add(P_NAME))
}

/// `util::Printable(ObjectSchema::ObjectType)`'s callback.
unsafe extern "C-unwind" fn print_object_type(os: *mut u8, data: *const u8) {
    object_type_print(os, *data as u32);
}

/// The `SchemaDifferenceExplainer` member for `change`.
unsafe fn explain(errors: *mut u8, c: *const u8) {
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
unsafe fn verify_no_errors(changes: *const u8, ty: ErrorType, visit: &mut dyn FnMut(*mut u8, *const u8)) {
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

/// `static bool ObjectStore::needs_migration(std::vector<SchemaChange> const&)`
#[export_name = "_ZN5realm11ObjectStore15needs_migrationERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn needs_migration(changes: *const u8) -> bool {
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

/// `static void ObjectStore::verify_no_changes_required(std::vector<SchemaChange> const&)`
#[export_name = "_ZN5realm11ObjectStore26verify_no_changes_requiredERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_no_changes_required(changes: *const u8) {
    verify_no_errors(changes, ErrorType::Mismatch, &mut |errors, c| explain(errors, c));
}

/// `static void ObjectStore::verify_no_migration_required(std::vector<SchemaChange> const&)`
#[export_name = "_ZN5realm11ObjectStore28verify_no_migration_requiredERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_no_migration_required(changes: *const u8) {
    verify_no_errors(changes, ErrorType::Mismatch, &mut |errors, c| match sc_kind(c) {
        ADD_TABLE | ADD_INITIAL_PROPERTIES | ADD_INDEX | REMOVE_INDEX => {}
        _ => explain(errors, c),
    });
}

/// `static bool ObjectStore::verify_valid_additive_changes(std::vector<SchemaChange> const&, bool)`
#[export_name = "_ZN5realm11ObjectStore29verify_valid_additive_changesERKSt6vectorINS_12SchemaChangeESaIS2_EEb"]
pub unsafe extern "C-unwind" fn verify_valid_additive_changes(changes: *const u8, update_indexes: u32) -> bool {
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

/// `static void ObjectStore::verify_valid_external_changes(std::vector<SchemaChange> const&)`
#[export_name = "_ZN5realm11ObjectStore29verify_valid_external_changesERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_valid_external_changes(changes: *const u8) {
    verify_no_errors(changes, ErrorType::External, &mut |errors, c| match sc_kind(c) {
        ADD_TABLE | ADD_INITIAL_PROPERTIES | ADD_PROPERTY | ADD_INDEX | REMOVE_INDEX => {}
        REMOVE_TABLE => emplace(errors, c"Class '%1' has been removed.", &[obj_name(c)]),
        _ => explain(errors, c),
    });
}

/// `static void ObjectStore::verify_compatible_for_immutable_and_readonly(std::vector<SchemaChange> const&)`
#[export_name = "_ZN5realm11ObjectStore44verify_compatible_for_immutable_and_readonlyERKSt6vectorINS_12SchemaChangeESaIS2_EE"]
pub unsafe extern "C-unwind" fn verify_compatible_for_immutable_and_readonly(changes: *const u8) {
    verify_no_errors(changes, ErrorType::ReadOnly, &mut |errors, c| match sc_kind(c) {
        ADD_TABLE | ADD_INITIAL_PROPERTIES | CHANGE_TABLE_TYPE | REMOVE_PROPERTY | ADD_INDEX | REMOVE_INDEX => {}
        _ => explain(errors, c),
    });
}

// ---------------------------------------------------------------------------
// Appliers
// ---------------------------------------------------------------------------

/// `apply_non_migration_changes(group, changes)`
unsafe fn apply_non_migration_changes(g: *mut u8, changes: *const u8) {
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
                table_add_search_index(t, rd::<i64>(p, P_COLUMN_KEY), ty);
            }
            REMOVE_INDEX => {
                let p = sc_ptr(c, SC_A);
                let t = (*tp).get(os);
                table_remove_search_index(t, rd::<i64>(p, P_COLUMN_KEY));
            }
            _ => explain(errors, c),
        }
    });
}

/// The appliers of `create_initial_tables` and `apply_pre_migration_changes`.
/// They differ in `ChangeTableType`, `RemoveProperty` and `ChangePrimaryKey`.
#[derive(Clone, Copy, PartialEq)]
enum Applier {
    InitialTables,
    PreMigration,
}

unsafe fn apply_changes(g: *mut u8, changes: *const u8, which: Applier) {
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
                    table_set_table_type(t, *sc_ptr(c, SC_B) as u32, 0);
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
                    table_remove_column(t, rd::<i64>(a, P_COLUMN_KEY));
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
                    table_set_primary_key_column(t, NULL_COL_KEY);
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

/// `static void ObjectStore::apply_additive_changes(Group&, std::vector<SchemaChange> const&, bool)`
#[export_name = "_ZN5realm11ObjectStore22apply_additive_changesERNS_5GroupERKSt6vectorINS_12SchemaChangeESaIS5_EEb"]
pub unsafe extern "C-unwind" fn apply_additive_changes(g: *mut u8, changes: *const u8, update_indexes: u32) {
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
                    table_remove_search_index(t, rd::<i64>(a, P_COLUMN_KEY));
                }
            }
            _ => {}
        }
        c = c.add(SCHEMA_CHANGE_SIZE);
    }
}

/// `apply_post_migration_changes(group, changes, initial_schema,
/// did_reread_schema, handle_backlinks_automatically)`
unsafe fn apply_post_migration_changes(g: *mut u8, changes: *const u8, initial_schema: *const u8, did_reread: bool, handle_backlinks: bool) {
    let mut table = TableHelper::new(g);
    let (mut c, e) = (vbegin(changes) as *const u8, vend(changes) as *const u8);
    while c != e {
        let os = sc_ptr(c, SC_OBJECT);
        let a = sc_ptr(c, SC_A);
        match sc_kind(c) {
            REMOVE_PROPERTY => {
                if vbegin(initial_schema) != vend(initial_schema) {
                    let target = schema_find_const(initial_schema, sd_of(os.add(OS_NAME)));
                    if os_property_for_name_const(target, sd_of(a.add(P_NAME))).is_null() {
                        throw_logic_error_formatted(
                            ERR_INVALID_PROPERTY,
                            c"Renamed property '%1.%2' does not exist.",
                            &[p_string(os.add(OS_NAME)), p_string(a.add(P_NAME))],
                        );
                    }
                }
                let t = table_for_object_type_mut(g, sd_of(os.add(OS_NAME)));
                table_remove_column(table_ref_arrow(&t), rd::<i64>(a, P_COLUMN_KEY));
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
                table_add_search_index(t, rd::<i64>(a, P_COLUMN_KEY), INDEX_GENERAL as i32);
            }
            REMOVE_INDEX => {
                let t = table.get(os);
                table_remove_search_index(t, rd::<i64>(a, P_COLUMN_KEY));
            }
            CHANGE_TABLE_TYPE => {
                let t = table.get(os);
                table_set_table_type(t, *sc_ptr(c, SC_B) as u32, handle_backlinks as u32);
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

/// `throw LogicError(code, util::format(fmt, values...))`: the message is a
/// temporary, destroyed once the exception is built.
unsafe fn throw_logic_error_formatted(code: i32, fmt: &core::ffi::CStr, values: &[Printable]) -> ! {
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

unsafe extern "C" fn logic_error_d1(this: *mut u8) {
    exception_d2(this)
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

// ---------------------------------------------------------------------------
// schema_from_group, set_schema_keys, delete_data_for_object, is_empty
// ---------------------------------------------------------------------------

/// `static Schema ObjectStore::schema_from_group(Group const&)`
#[export_name = "_ZN5realm11ObjectStore17schema_from_groupERKNS_5GroupE"]
pub unsafe extern "C-unwind" fn schema_from_group(ret: *mut u8, g: *const u8) -> *mut u8 {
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
                object_schema_from_group(e, g, object_type, key);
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

#[cold]
unsafe fn unreachable_realloc() -> ! {
    // `vector<ObjectSchema>::_M_realloc_insert` cannot be reached after
    // `reserve(group.size())`.
    core::hint::unreachable_unchecked()
}

/// `static void ObjectStore::set_schema_keys(Group const&, Schema&)`
#[export_name = "_ZN5realm11ObjectStore15set_schema_keysERKNS_5GroupERNS_6SchemaE"]
pub unsafe extern "C-unwind" fn set_schema_keys(g: *const u8, schema: *mut u8) {
    let (mut os, e) = (vbegin(schema), vend(schema));
    while os != e {
        let table = table_for_object_type_mut(g as *mut u8, sd_of(os.add(OS_NAME)));
        if crate::table_ref::const_table_ref_bool((&raw const table).cast()) {
            wr::<u32>(os, OS_TABLE_KEY, table_key(const_table_ref_arrow(&table)));
            let persisted = os.add(OS_PERSISTED);
            let (mut p, pe) = (vbegin(persisted), vend(persisted));
            while p != pe {
                let t = const_table_ref_arrow(&table);
                wr::<i64>(p, P_COLUMN_KEY, table_get_column_key(t, sd_of(p.add(P_NAME))));
                p = p.add(PROPERTY_SIZE);
            }
        }
        os = os.add(OS_SIZE);
    }
}

/// `static void ObjectStore::delete_data_for_object(Group&, StringData)`
#[export_name = "_ZN5realm11ObjectStore22delete_data_for_objectERNS_5GroupENS_10StringDataE"]
pub unsafe extern "C-unwind" fn delete_data_for_object(g: *mut u8, object_type: StringData) {
    let table = table_for_object_type_mut(g, object_type);
    if crate::table_ref::const_table_ref_bool((&raw const table).cast()) {
        group_remove_table(g, table_key(table_ref_arrow(&table)));
    }
}

/// `static bool ObjectStore::is_empty(Group const&)`
#[export_name = "_ZN5realm11ObjectStore8is_emptyERKNS_5GroupE"]
pub unsafe extern "C-unwind" fn is_empty(g: *const u8) -> bool {
    let mut empty = true;
    for_each_table_key(g, |key| {
        let table = group_get_table_by_key(g, key);
        let object_type = sd_bytes(object_type_for_table_name(table_get_name(const_table_ref_arrow(&table))));
        if object_type.is_empty() || object_type.starts_with(b"__") {
            return true;
        }
        let t = const_table_ref_arrow(&table);
        if rd::<usize>(t, L::Table_m_clusters + L::ClusterTree_m_size) != 0 {
            empty = false;
            return false;
        }
        true
    });
    empty
}

// ---------------------------------------------------------------------------
// rename_property
// ---------------------------------------------------------------------------

/// `static void ObjectStore::rename_property(Group&, Schema& target_schema,
/// StringData object_type, StringData old_name, StringData new_name)`
#[export_name = "_ZN5realm11ObjectStore15rename_propertyERNS_5GroupERNS_6SchemaENS_10StringDataES5_S5_"]
pub unsafe extern "C-unwind" fn rename_property(g: *mut u8, target_schema: *mut u8, object_type: StringData, old_name: StringData, new_name: StringData) {
    let table = table_for_object_type_mut(g, object_type);
    let sdp = |s: StringData| -> Printable {
        let mut p = core::mem::MaybeUninit::<Printable>::uninit();
        printable_from_string_data(p.as_mut_ptr(), s);
        p.assume_init()
    };
    if !crate::table_ref::const_table_ref_bool((&raw const table).cast()) {
        throw_logic_error_formatted(
            ERR_NO_SUCH_TABLE,
            c"Cannot rename properties for type '%1' because it does not exist.",
            &[sdp(object_type)],
        );
    }
    let target = schema_find(target_schema, object_type);
    if target == vend(target_schema) {
        throw_logic_error_formatted(
            ERR_NO_SUCH_TABLE,
            c"Cannot rename properties for type '%1' because it has been removed from the Realm.",
            &[sdp(object_type)],
        );
    }
    if !os_property_for_name(target, old_name).is_null() {
        throw_logic_error_formatted(
            ERR_ILLEGAL_OPERATION,
            c"Cannot rename property '%1.%2' to '%3' because the source property still exists.",
            &[sdp(object_type), sdp(old_name), sdp(new_name)],
        );
    }
    let mut osb = [0u64; OS_SIZE / 8];
    let table_os = osb.as_mut_ptr() as *mut u8;
    object_schema_from_group(table_os, g, object_type, table_key(table_ref_arrow(&table)));
    let _gos = OnDrop(|| object_schema_d1(table_os));
    let old_property = os_property_for_name(table_os, old_name);
    if old_property.is_null() {
        throw_logic_error_formatted(
            ERR_INVALID_PROPERTY,
            c"Cannot rename property '%1.%2' because it does not exist.",
            &[sdp(object_type), sdp(old_name)],
        );
    }
    let new_property = os_property_for_name(table_os, new_name);
    if new_property.is_null() {
        // Renaming to an intermediate property of a multi-version migration.
        table_rename_column(table_ref_arrow(&table), rd::<i64>(old_property, P_COLUMN_KEY), new_name);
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
    table_remove_column(table_ref_arrow(&table), rd::<i64>(new_property, P_COLUMN_KEY));
    table_rename_column(table_ref_arrow(&table), rd::<i64>(old_property, P_COLUMN_KEY), new_name);
    let prop = os_property_for_name(target, new_name);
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
        make_property_optional(table_ref_deref(&table), p2.ptr());
    }
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `InvalidSchemaVersionException(old_version, new_version, must_exactly_equal)`
unsafe fn invalid_schema_version_ctor(this: *mut u8, old_version: u64, new_version: u64, must_exactly_equal: bool) {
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

#[export_name = "_ZN5realm29InvalidSchemaVersionExceptionC2Emmb"]
pub unsafe extern "C-unwind" fn invalid_schema_version_c2(this: *mut u8, old_version: u64, new_version: u64, must_exactly_equal: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    invalid_schema_version_ctor(this, old_version, new_version, must_exactly_equal as u8 != 0)
}
#[export_name = "_ZN5realm29InvalidSchemaVersionExceptionC1Emmb"]
pub unsafe extern "C-unwind" fn invalid_schema_version_c1(this: *mut u8, old_version: u64, new_version: u64, must_exactly_equal: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    invalid_schema_version_ctor(this, old_version, new_version, must_exactly_equal as u8 != 0)
}

/// `append_errors(message, errors)`
unsafe fn append_errors(message: *mut u8, errors: *const u8) {
    let (mut e, end) = (vbegin(errors) as *const u8, vend(errors) as *const u8);
    while e != end {
        s_append(message, b"\n- ");
        s_append(message, s_bytes(e));
        e = e.add(STR);
    }
}

/// The schema exceptions' constructors: `LogicError(code, [&] { message =
/// header; append_errors; (append_line) ; return message; }())`, then the
/// vtable.
unsafe fn schema_exception_ctor(this: *mut u8, errors: *const u8, code: i32, header: &[u8], dev_mode_line: bool, vt: *const u8) {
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

unsafe fn schema_validation_ctor(this: *mut u8, errors: *const u8) {
    schema_exception_ctor(
        this,
        errors,
        ERR_SCHEMA_VALIDATION_FAILED,
        b"Schema validation failed due to the following errors:",
        false,
        crate::exceptions::SchemaValidationException::VTABLE.as_ptr().cast(),
    )
}
unsafe fn schema_mismatch_ctor(this: *mut u8, errors: *const u8) {
    schema_exception_ctor(
        this,
        errors,
        ERR_SCHEMA_MISMATCH,
        b"Migration is required due to the following errors:",
        false,
        crate::exceptions::SchemaMismatchException::VTABLE.as_ptr().cast(),
    )
}
unsafe fn read_only_ctor(this: *mut u8, errors: *const u8) {
    schema_exception_ctor(
        this,
        errors,
        ERR_INVALID_SCHEMA_CHANGE,
        b"The following changes cannot be made in read-only schema mode:",
        false,
        crate::exceptions::InvalidReadOnlySchemaChangeException::VTABLE.as_ptr().cast(),
    )
}
unsafe fn additive_ctor(this: *mut u8, errors: *const u8) {
    schema_exception_ctor(
        this,
        errors,
        ERR_INVALID_SCHEMA_CHANGE,
        b"The following changes cannot be made in additive-only schema mode:",
        true,
        crate::exceptions::InvalidAdditiveSchemaChangeException::VTABLE.as_ptr().cast(),
    )
}
unsafe fn external_ctor(this: *mut u8, errors: *const u8) {
    schema_exception_ctor(
        this,
        errors,
        ERR_INVALID_SCHEMA_CHANGE,
        b"Unsupported schema changes were made by another client or process:",
        true,
        crate::exceptions::InvalidExternalSchemaChangeException::VTABLE.as_ptr().cast(),
    )
}

macro_rules! schema_exception_exports {
    ($c1:literal, $c2:literal, $ctor:ident) => {
        const _: () = {
            #[export_name = $c1]
            pub unsafe extern "C-unwind" fn c1(this: *mut u8, errors: *const u8) {
                $ctor(this, errors)
            }
            #[export_name = $c2]
            pub unsafe extern "C-unwind" fn c2(this: *mut u8, errors: *const u8) {
                $ctor(this, errors)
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
