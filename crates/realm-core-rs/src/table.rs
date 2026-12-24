//! `Table` (table.cpp): the table accessor.
//!
//! A `Table` is 0x590 bytes, built in place by `Group` (group.rs) through the
//! `Table(Replication* const*, Allocator&)` constructor:
//!
//! | offset | member |
//! |---|---|
//! | 0x000 | `WrappedAllocator m_alloc` (0x48) |
//! | 0x048 | `Array m_top` |
//! | 0x0b8 | `Spec m_spec` |
//! | 0x360 | `ClusterTree m_clusters` |
//! | 0x390 | `std::unique_ptr<ClusterTree> m_tombstones` |
//! | 0x398 | `TableKey m_key` |
//! | 0x3a0 | `Array m_index_refs` |
//! | 0x410 | `Array m_opposite_table` |
//! | 0x480 | `Array m_opposite_column` |
//! | 0x4f0 | `std::vector<std::unique_ptr<SearchIndex>> m_index_accessors` |
//! | 0x508 | `ColKey m_primary_key_col` |
//! | 0x510 | `Replication* const* m_repl` |
//! | 0x518 | `bool m_is_frozen` |
//! | 0x519 | `util::Optional<bool> m_has_any_embedded_objects` |
//! | 0x520 | `TableRef m_own_ref` |
//! | 0x530 | `std::vector<ColKey> m_leaf_ndx2colkey` |
//! | 0x548 | `std::vector<ColKey::Idx> m_spec_ndx2leaf_ndx` |
//! | 0x560 | `std::vector<size_t> m_leaf_ndx2spec_ndx` |
//! | 0x578 | `Type m_table_type` |
//! | 0x580 | `uint64_t m_in_file_version_at_transaction_boundary` |
//! | 0x588 | `AtomicLifeCycleCookie m_cookie` |
//!
//! Every member function the hybrid reaches is here, in the oracle's order of
//! out-of-line calls and allocations. The submodules split the class by
//! concern: columns.rs (schema changes), index.rs (search indexes),
//! objects.rs (object creation and removal, primary keys, hashing), agg.rs
//! (aggregates), nullability.rs (`set_nullability` / `convert_column`),
//! migrate.rs (file format upgrades), json.rs (`schema_to_json`) and
//! misc.rs (the small accessors).

#![allow(clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicU64, Ordering};

use crate::abi::array::{ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::cxx::{operator_delete, operator_new};
use crate::obj::{Obj, TRef};
use crate::to_string::{ostream_insert, Ostream};

pub(crate) mod aggregates;
pub(crate) mod columns;
pub(crate) mod index;
pub(crate) mod json;
pub(crate) mod migrations;
pub(crate) mod misc;
pub(crate) mod nullability;
pub(crate) mod objects;
pub(crate) mod queries;
pub(crate) mod vec;

core::arch::global_asm!(include_str!("table/rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

pub(crate) const SIZE: usize = 0x590;
pub(crate) const ALLOC: usize = 0x0;
pub(crate) const TOP: usize = 0x48;
pub(crate) const SPEC: usize = 0xb8;
pub(crate) const CLUSTERS: usize = 0x360;
pub(crate) const TOMBSTONES: usize = 0x390;
pub(crate) const KEY: usize = 0x398;
pub(crate) const INDEX_REFS: usize = 0x3a0;
pub(crate) const OPPOSITE_TABLE: usize = 0x410;
pub(crate) const OPPOSITE_COLUMN: usize = 0x480;
pub(crate) const INDEX_ACCESSORS: usize = 0x4f0;
pub(crate) const PRIMARY_KEY_COL: usize = 0x508;
pub(crate) const REPL: usize = 0x510;
pub(crate) const IS_FROZEN: usize = 0x518;
pub(crate) const HAS_ANY_EMBEDDED: usize = 0x519;
pub(crate) const OWN_REF: usize = 0x520;
pub(crate) const LEAF_NDX2COLKEY: usize = 0x530;
pub(crate) const SPEC_NDX2LEAF_NDX: usize = 0x548;
pub(crate) const LEAF_NDX2SPEC_NDX: usize = 0x560;
pub(crate) const TABLE_TYPE: usize = 0x578;
pub(crate) const IN_FILE_VERSION: usize = 0x580;
pub(crate) const COOKIE: usize = 0x588;

const _: () = assert!(SIZE == L::Table_SIZE && KEY == L::Table_m_key && CLUSTERS == L::Table_m_clusters);
const _: () = assert!(SPEC == L::Table_m_spec && TOMBSTONES == L::Table_m_tombstones && REPL == L::Table_m_repl);
const _: () = assert!(IS_FROZEN == L::Table_m_is_frozen && OWN_REF == L::Table_m_own_ref);
const _: () = assert!(LEAF_NDX2COLKEY == L::Table_m_leaf_ndx2colkey && SPEC_NDX2LEAF_NDX == L::Table_m_spec_ndx2leaf_ndx);
const _: () = assert!(LEAF_NDX2SPEC_NDX == L::Table_m_leaf_ndx2spec_ndx && TABLE_TYPE == L::Table_m_table_type);
const _: () = assert!(COOKIE == L::Table_m_cookie && ALLOC == L::Table_m_alloc);

// `Spec` members (spec.hpp): the top array, then its five sub-arrays.
pub(crate) const SPEC_TOP: usize = SPEC;
pub(crate) const SPEC_TYPES: usize = SPEC + 0x70;
pub(crate) const SPEC_NAMES: usize = SPEC + 0xe0;
pub(crate) const SPEC_ATTR: usize = SPEC + 0x150;
pub(crate) const SPEC_ENUMKEYS: usize = SPEC + 0x1c0;
pub(crate) const SPEC_KEYS: usize = SPEC + 0x230;
pub(crate) const SPEC_NUM_PUBLIC_COLUMNS: usize = SPEC + 0x2a0;

// `m_top` slots.
pub(crate) const TOP_SPEC: usize = 0;
pub(crate) const TOP_CLUSTER_TREE: usize = 2;
pub(crate) const TOP_KEY: usize = 3;
pub(crate) const TOP_SEARCH_INDEXES: usize = 4;
pub(crate) const TOP_COLUMN_KEY: usize = 5;
pub(crate) const TOP_VERSION: usize = 6;
pub(crate) const TOP_OPPOSITE_TABLE: usize = 7;
pub(crate) const TOP_OPPOSITE_COLUMN: usize = 8;
pub(crate) const TOP_SEQUENCE_NUMBER: usize = 9;
pub(crate) const TOP_COLLISION_MAP: usize = 10;
pub(crate) const TOP_PK_COL: usize = 11;
pub(crate) const TOP_FLAGS: usize = 12;
pub(crate) const TOP_TOMBSTONES: usize = 13;

pub(crate) const TABLE_TYPE_MASK: u64 = 0x3;

// Cookies.
pub(crate) const COOKIE_CREATED: u32 = 0x1234;
pub(crate) const COOKIE_TRANSACTION_ENDED: u32 = 0xcafe;
pub(crate) const COOKIE_INITIALIZED: u32 = 0xbeef;
pub(crate) const COOKIE_REMOVED: u32 = 0xbabe;
pub(crate) const COOKIE_VOID: u32 = 0x5678;
pub(crate) const COOKIE_DELETED: u32 = 0xdead;
const _: () = assert!(L::Table_cookie_removed == COOKIE_REMOVED as u64 && L::Table_cookie_transaction_ended == COOKIE_TRANSACTION_ENDED as u64);

// `ColKey` bits.
pub(crate) const COLKEY_NULL: i64 = 0x7fff_ffff_ffff_ffff;
pub(crate) const TABLEKEY_NULL: i64 = 0x7fff_ffff;

#[inline]
pub(crate) fn col_index(ck: i64) -> usize {
    (ck as u64 & 0xffff) as usize
}
#[inline]
pub(crate) fn col_type(ck: i64) -> i32 {
    ((ck as u64 >> 16) & 0x3f) as i32
}
#[inline]
pub(crate) fn col_attrs(ck: i64) -> u32 {
    ((ck as u64 >> 22) & 0xff) as u32
}
pub(crate) const ATTR_INDEXED: u32 = 1;
pub(crate) const ATTR_NULLABLE: u32 = 16;
pub(crate) const ATTR_LIST: u32 = 32;
pub(crate) const ATTR_DICTIONARY: u32 = 64;
pub(crate) const ATTR_SET: u32 = 128;
pub(crate) const ATTR_FULLTEXT_INDEXED: u32 = 256;
pub(crate) const ATTR_COLLECTION: u32 = ATTR_LIST | ATTR_DICTIONARY | ATTR_SET;

pub(crate) const COL_TYPE_INT: i32 = 0;
pub(crate) const COL_TYPE_BOOL: i32 = 1;
pub(crate) const COL_TYPE_STRING: i32 = 2;
pub(crate) const COL_TYPE_BINARY: i32 = 4;
pub(crate) const COL_TYPE_MIXED: i32 = 6;
pub(crate) const COL_TYPE_TIMESTAMP: i32 = 8;
pub(crate) const COL_TYPE_FLOAT: i32 = 9;
pub(crate) const COL_TYPE_DOUBLE: i32 = 10;
pub(crate) const COL_TYPE_DECIMAL: i32 = 11;
pub(crate) const COL_TYPE_LINK: i32 = 12;
pub(crate) const COL_TYPE_BACKLINK: i32 = 14;
pub(crate) const COL_TYPE_OBJECTID: i32 = 15;
pub(crate) const COL_TYPE_TYPEDLINK: i32 = 16;
pub(crate) const COL_TYPE_UUID: i32 = 17;

// ---------------------------------------------------------------------------
// Field access
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn fld<T>(t: *const u8, off: usize) -> *mut T {
    t.add(off) as *mut T
}
#[inline]
pub(crate) unsafe fn rd<T: Copy>(t: *const u8, off: usize) -> T {
    *fld::<T>(t, off)
}
#[inline]
pub(crate) unsafe fn wr<T>(t: *const u8, off: usize, v: T) {
    *fld::<T>(t, off) = v
}
#[inline]
pub(crate) unsafe fn arr(t: *const u8, off: usize) -> ArrayPtr {
    ArrayPtr(t.add(off) as *mut u8)
}
#[inline]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    *((*(obj as *const *const u8)).add(slot) as *const *const u8)
}

/// `Replication* Table::get_repl() const`: `*m_repl`.
#[inline]
pub(crate) unsafe fn get_repl(t: *const u8) -> *mut u8 {
    *rd::<*const *mut u8>(t, REPL)
}
#[inline]
pub(crate) unsafe fn key(t: *const u8) -> u32 {
    rd(t, KEY)
}
#[inline]
pub(crate) unsafe fn bump_content_version(t: *const u8) {
    (*fld::<AtomicU64>(t, L::Allocator_m_content_versioning_counter)).fetch_add(1, Ordering::AcqRel);
}
#[inline]
pub(crate) unsafe fn bump_storage_version(t: *const u8) {
    (*fld::<AtomicU64>(t, L::Allocator_m_storage_versioning_counter)).fetch_add(1, Ordering::AcqRel);
}

/// A `std::vector<T>` header.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Vec3<T> {
    pub b: *mut T,
    pub e: *mut T,
    pub c: *mut T,
}
const _: () = assert!(core::mem::size_of::<Vec3<u8>>() == 24);
impl<T> Vec3<T> {
    pub(crate) fn len(&self) -> usize {
        (self.e as usize - self.b as usize) / core::mem::size_of::<T>()
    }
}
#[inline]
pub(crate) unsafe fn vec<T>(t: *const u8, off: usize) -> *mut Vec3<T> {
    fld::<Vec3<T>>(t, off)
}

/// `ColKey Table::leaf_ndx2colkey(ColKey::Idx) const`
#[inline]
pub(crate) unsafe fn leaf_ndx2colkey(t: *const u8, idx: usize) -> i64 {
    let v = &*vec::<i64>(t, LEAF_NDX2COLKEY);
    if idx < v.len() {
        *v.b.add(idx)
    } else {
        COLKEY_NULL
    }
}
/// `size_t Table::leaf_ndx2spec_ndx(ColKey::Idx) const`
#[inline]
pub(crate) unsafe fn leaf_ndx2spec_ndx(t: *const u8, idx: usize) -> usize {
    *(*vec::<usize>(t, LEAF_NDX2SPEC_NDX)).b.add(idx)
}
/// `size_t Table::colkey2spec_ndx(ColKey) const`
#[inline]
pub(crate) unsafe fn colkey2spec_ndx(t: *const u8, ck: i64) -> usize {
    leaf_ndx2spec_ndx(t, col_index(ck))
}
/// `ColKey Table::spec_ndx2colkey(size_t) const`
#[inline]
pub(crate) unsafe fn spec_ndx2colkey(t: *const u8, spec_ndx: usize) -> i64 {
    let leaf = *(*vec::<u32>(t, SPEC_NDX2LEAF_NDX)).b.add(spec_ndx);
    leaf_ndx2colkey(t, leaf as usize)
}
/// `Spec::get_public_column_count()`
#[inline]
pub(crate) unsafe fn public_column_count(t: *const u8) -> usize {
    rd(t, SPEC_NUM_PUBLIC_COLUMNS)
}
/// `Spec::get_column_count()`: the size of the types array.
#[inline]
pub(crate) unsafe fn spec_column_count(t: *const u8) -> usize {
    arr(t, SPEC_TYPES).size()
}
/// `Table::get_column_attr(ColKey)`: the spec's attribute word.
pub(crate) unsafe fn spec_column_attr(t: *const u8, spec_ndx: usize) -> u32 {
    arr(t, SPEC_ATTR).get(spec_ndx) as u32
}

// ---------------------------------------------------------------------------
// Out-of-line members of other units
// ---------------------------------------------------------------------------

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm5Table12check_columnENS_6ColKeyE"]
    pub(crate) fn check_column(t: *const u8, ck: i64);
    #[link_name = "_ZN5realm16ArrayStringShort3setEmNS_10StringDataE"]
    pub(crate) fn array_string_short_set(a: *mut u8, ndx: usize, v: StringData);
    #[link_name = "_ZN5realm11ClusterTreeC1EPNS_5TableERNS_9AllocatorEm"]
    pub(crate) fn cluster_tree_c1(ct: *mut u8, owner: *mut u8, alloc: *mut u8, top_position: usize);
    #[link_name = "_ZN5realm11ClusterTreeD1Ev"]
    pub(crate) fn cluster_tree_d1(ct: *mut u8);
    #[link_name = "_ZN5realm9Allocator20get_instance_versionEv"]
    pub(crate) fn allocator_get_instance_version(a: *mut u8) -> u64;
}

#[allow(improper_ctypes)]
extern "C" {
    #[link_name = "_ZTVN5realm16WrappedAllocatorE"]
    static WRAPPED_ALLOCATOR_VTABLE: [*const u8; 12];
    #[link_name = "_ZTVN5realm5ArrayE"]
    static ARRAY_VTABLE: [*const u8; 20];
    #[link_name = "_ZTVN5realm16ArrayStringShortE"]
    static ARRAY_STRING_SHORT_VTABLE: [*const u8; 20];
}

// ---------------------------------------------------------------------------
// Statics, free functions
// ---------------------------------------------------------------------------

/// `Replication* Table::g_dummy_replication`
#[export_name = "_ZN5realm5Table19g_dummy_replicationE"]
pub static mut G_DUMMY_REPLICATION: *mut u8 = core::ptr::null_mut();

/// `bool TableVersions::operator==(const TableVersions&) const`: a vector of
/// `{TableKey, uint64_t}`; only the versions are compared.
#[export_name = "_ZNK5realm13TableVersionseqERKS0_"]
pub unsafe extern "C" fn table_versions_eq(this: *const u8, other: *const u8) -> bool {
    let (a, b) = (&*this.cast::<Vec3<[u64; 2]>>(), &*other.cast::<Vec3<[u64; 2]>>());
    if a.len() != b.len() {
        return false;
    }
    for i in 0..a.len() {
        if (*a.b.add(i))[1] != (*b.b.add(i))[1] {
            return false;
        }
    }
    true
}

/// `const char* get_data_type_name(DataType) noexcept`
#[export_name = "_ZN5realm18get_data_type_nameENS_8DataTypeE"]
pub extern "C" fn get_data_type_name(t: i32) -> *const u8 {
    let s: &'static [u8] = match t {
        0 => b"int\0",
        1 => b"bool\0",
        9 => b"float\0",
        10 => b"double\0",
        2 => b"string\0",
        4 => b"binary\0",
        8 => b"timestamp\0",
        15 => b"objectId\0",
        11 => b"decimal128\0",
        17 => b"uuid\0",
        6 => b"mixed\0",
        12 => b"link\0",
        16 => b"typedLink\0",
        18 => b"@type\0",
        22 => b"geospatial\0",
        -1 => b"null\0",
        _ => b"unknown\0",
    };
    s.as_ptr()
}

/// `std::ostream& operator<<(std::ostream&, Table::Type)`
#[export_name = "_ZN5realmlsERSoNS_5Table4TypeE"]
pub unsafe extern "C-unwind" fn table_type_out(o: *mut Ostream, t: u32) -> *mut Ostream {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let t: u8 = t as u8;
    match t {
        0 => ostream_insert(o, b"TopLevel".as_ptr(), 8),
        1 => ostream_insert(o, b"Embedded".as_ptr(), 8),
        2 => ostream_insert(o, b"TopLevelAsymmetric".as_ptr(), 18),
        _ => {
            let o = ostream_insert(o, b"Invalid table type: ".as_ptr(), 20);
            // `operator<<(ostream&, unsigned char)`: one character.
            ostream_insert(o, &t, 1)
        }
    }
}

// ---------------------------------------------------------------------------
// Construction and destruction
// ---------------------------------------------------------------------------

/// The inline `Array(Allocator&)` constructor at `p`: the stores the oracle
/// makes (`m_ref` is left uninitialised, as in the C++).
pub(crate) unsafe fn array_ctor(p: *mut u8, alloc: *mut u8, vt: *const u8) {
    wr(p, 0, vt.add(0x10));
    wr::<u64>(p, 0x08, 0);
    wr(p, 0x18, alloc);
    wr::<u64>(p, 0x20, 0);
    wr::<u64>(p, 0x28, 0);
    wr::<u32>(p, 0x30, 0);
    wr::<u8>(p, 0x34, 0);
    wr(p, 0x38, vt.add(0x50));
    wr::<u64>(p, 0x40, 0);
    wr::<u64>(p, 0x48, 0);
    wr::<u64>(p, 0x50, 0);
    wr::<u8>(p, 0x68, 0);
}

/// `Table::Table(Replication* const* repl, Allocator& alloc)`
#[export_name = "_ZN5realm5TableC1EPKPNS_11ReplicationERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_c1(t: *mut u8, repl: *const *mut u8, a: *mut u8) {
    // WrappedAllocator(alloc)
    wr(t, 0x40, a);
    wr::<u64>(t, 0x18, 0);
    wr::<u64>(t, 0x30, 0);
    wr::<u8>(t, 0x38, 0);
    wr(t, 0, (&raw const WRAPPED_ALLOCATOR_VTABLE).cast::<u8>().add(0x10));
    wr::<[u64; 2]>(t, 0x08, [0, 0]);
    wr::<[u64; 2]>(t, 0x20, [0, 0]);
    wr::<u64>(t, 0x08, rd::<u64>(a, L::Allocator_m_baseline));
    wr::<u64>(t, 0x10, 0);
    let rt = (*fld::<AtomicU64>(a, L::Allocator_m_ref_translation_ptr)).load(Ordering::SeqCst);
    (*fld::<AtomicU64>(t, L::Allocator_m_ref_translation_ptr)).swap(rt, Ordering::SeqCst);

    let avt = (&raw const ARRAY_VTABLE).cast::<u8>();
    // m_top, then the Spec's top, types, names (ArrayStringShort), attr,
    // enumkeys and keys arrays.
    array_ctor(t.add(TOP), t, avt);
    array_ctor(t.add(SPEC_TOP), t, avt);
    array_ctor(t.add(SPEC_TYPES), t, avt);
    let ssvt = (&raw const ARRAY_STRING_SHORT_VTABLE).cast::<u8>();
    array_ctor(t.add(SPEC_NAMES), t, avt);
    wr(t, SPEC_NAMES, ssvt.add(0x10));
    wr(t, SPEC_NAMES + 0x38, ssvt.add(0x50));
    wr::<u8>(t, SPEC_NAMES + 0x6c, 0);
    array_ctor(t.add(SPEC_ATTR), t, avt);
    array_ctor(t.add(SPEC_ENUMKEYS), t, avt);
    array_ctor(t.add(SPEC_KEYS), t, avt);
    wr::<u64>(t, SPEC_NUM_PUBLIC_COLUMNS, 0);
    // The Spec constructor's set_parent calls.
    let spec_parent = t.add(SPEC_TOP + 0x38);
    for (off, ndx) in [(SPEC_TYPES, 0u32), (SPEC_NAMES, 1), (SPEC_ATTR, 2), (SPEC_ENUMKEYS, 4), (SPEC_KEYS, 5)] {
        wr(t, off + 0x28, spec_parent);
        wr::<u32>(t, off + 0x30, ndx);
    }
    cluster_tree_c1(t.add(CLUSTERS), t, t, TOP_CLUSTER_TREE);

    wr::<u64>(t, TOMBSTONES, 0);
    wr::<u32>(t, KEY, TABLEKEY_NULL as u32);
    array_ctor(t.add(INDEX_REFS), t, avt);
    array_ctor(t.add(OPPOSITE_TABLE), t, avt);
    array_ctor(t.add(OPPOSITE_COLUMN), t, avt);
    wr::<[u64; 3]>(t, INDEX_ACCESSORS, [0; 3]);
    wr::<i64>(t, PRIMARY_KEY_COL, COLKEY_NULL);
    wr(t, REPL, repl);
    wr::<u8>(t, IS_FROZEN, 0);
    wr::<u8>(t, HAS_ANY_EMBEDDED + 1, 0);
    let iv = allocator_get_instance_version(a);
    wr(t, OWN_REF, t);
    wr::<u64>(t, OWN_REF + 8, iv);
    wr::<u64>(t, IN_FILE_VERSION, 0);
    wr::<u8>(t, TABLE_TYPE, 0);
    // set_parent of the spec, index refs and opposite arrays on m_top.
    let top_parent = t.add(TOP + 0x38);
    wr(t, SPEC_TOP + 0x28, top_parent);
    wr::<u32>(t, SPEC_TOP + 0x30, TOP_SPEC as u32);
    wr(t, INDEX_REFS + 0x28, top_parent);
    wr::<u32>(t, INDEX_REFS + 0x30, TOP_SEARCH_INDEXES as u32);
    wr(t, OPPOSITE_TABLE + 0x28, top_parent);
    wr::<u32>(t, OPPOSITE_TABLE + 0x30, TOP_OPPOSITE_TABLE as u32);
    wr(t, OPPOSITE_COLUMN + 0x28, top_parent);
    wr::<u32>(t, OPPOSITE_COLUMN + 0x30, TOP_OPPOSITE_COLUMN as u32);
    wr::<[u64; 9]>(t, LEAF_NDX2COLKEY, [0; 9]);
    wr::<u32>(t, COOKIE, COOKIE_CREATED);
}

extern "C-unwind" {
    #[link_name = "_ZN5realm4SpecD1Ev"]
    fn spec_d1(s: *mut u8);
}

/// `delete p` through the virtual deleting destructor (vtable slot 1).
#[inline]
pub(crate) unsafe fn virtual_d0(p: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(p, 8));
    f(p)
}

/// `operator delete(v.begin, capacity bytes)` for a vector's storage.
#[inline]
pub(crate) unsafe fn vec_free<T>(v: *mut Vec3<T>) {
    let b = (*v).b;
    if !b.is_null() {
        operator_delete(b.cast(), (*v).c as usize - b as usize);
    }
}

/// `Table::~Table()`
#[export_name = "_ZN5realm5TableD1Ev"]
pub unsafe extern "C-unwind" fn table_d1(t: *mut u8) {
    if !arr(t, TOP).data().is_null() {
        // A standalone table owns its memory.
        if arr(t, TOP).parent().is_null() {
            arr(t, TOP).destroy_deep();
        }
        misc::fully_detach(t);
    }
    wr::<u32>(t, COOKIE, COOKIE_DELETED);
    destroy_members(t);
}

/// The member destructors of `~Table()` (also run when the body of
/// `Table(Allocator&)` unwinds).
unsafe fn destroy_members(t: *mut u8) {
    vec_free(vec::<usize>(t, LEAF_NDX2SPEC_NDX));
    vec_free(vec::<u32>(t, SPEC_NDX2LEAF_NDX));
    vec_free(vec::<i64>(t, LEAF_NDX2COLKEY));
    let v = vec::<*mut u8>(t, INDEX_ACCESSORS);
    let mut p = (*v).b;
    while p != (*v).e {
        if !(*p).is_null() {
            virtual_d0(*p);
        }
        p = p.add(1);
    }
    vec_free(v);
    let tomb: *mut u8 = rd(t, TOMBSTONES);
    if !tomb.is_null() {
        virtual_d0(tomb);
    }
    cluster_tree_d1(t.add(CLUSTERS));
    spec_d1(t.add(SPEC));
}

/// Frees an `operator new` block if a constructor unwinds before `release`.
pub(crate) struct DeleteGuard(*mut u8, usize);
impl DeleteGuard {
    pub(crate) fn new(p: *mut u8, n: usize) -> Self {
        DeleteGuard(p, n)
    }
    pub(crate) fn release(mut self) {
        self.0 = core::ptr::null_mut();
    }
}
impl Drop for DeleteGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { operator_delete(self.0, self.1) }
        }
    }
}

/// `REALM_UNREACHABLE()` in table.cpp.
#[cold]
pub(crate) unsafe fn unreachable_code(line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), columns::TABLE_CPP.as_ptr(), line, &mut empty)
}

pub(crate) use crate::obj::{throw_illegal_operation, throw_illegal_operation_fmt};
pub(crate) use columns::{get_opposite_column, get_opposite_table, get_parent_group, TYPE_EMBEDDED, TYPE_TOP_LEVEL, TYPE_TOP_LEVEL_ASYMMETRIC};

/// `Table::Table(Replication* const*, Allocator&)` (base-object variant)
#[export_name = "_ZN5realm5TableC2EPKPNS_11ReplicationERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_c2(t: *mut u8, repl: *const *mut u8, a: *mut u8) {
    table_c1(t, repl, a)
}

/// `Table::~Table()` (base-object variant)
#[export_name = "_ZN5realm5TableD2Ev"]
pub unsafe extern "C-unwind" fn table_d2(t: *mut u8) {
    table_d1(t)
}

/// `Table::Table(Allocator&)`: a free-standing table with its own empty
/// top array.
#[export_name = "_ZN5realm5TableC1ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_alloc_c1(t: *mut u8, a: *mut u8) {
    table_c1(t, (&raw const G_DUMMY_REPLICATION).cast(), a);
    // The member initialisers leave the cookie at its default.
    wr::<u32>(t, COOKIE, 0);
    struct Unwind(*mut u8);
    impl Drop for Unwind {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { destroy_members(self.0) }
            }
        }
    }
    let mut g = Unwind(t);
    let r = misc::create_empty_table(t, TABLEKEY_NULL as u32);
    columns::init(t, r, core::ptr::null_mut(), 0, (true) as u32, (false) as u32);
    g.0 = core::ptr::null_mut();
}
#[export_name = "_ZN5realm5TableC2ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn table_alloc_c2(t: *mut u8, a: *mut u8) {
    table_alloc_c1(t, a)
}
