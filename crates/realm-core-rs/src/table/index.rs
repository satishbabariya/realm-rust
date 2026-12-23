//! Search indexes: creating, refreshing, populating, updating and removing
//! the `StringIndex` accessors in `m_index_accessors`.

use super::columns::{assert_release_failed, vslot};
use super::*;
use crate::array_mixed::Mixed;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cxx::PendingException;
use crate::db::{p_bytes, Printable};

// SearchIndex vtable slots.
pub(crate) const VS_SI_INSERT: usize = 0x10;
pub(crate) const VS_SI_ERASE: usize = 0x40;
pub(crate) const VS_SI_CLEAR: usize = 0x48;
pub(crate) const VS_SI_INSERT_BULK: usize = 0x60;
pub(crate) const VS_SI_INSERT_BULK_LIST: usize = 0x68;

// Cluster members the bulk-insert lambdas read.
const CLUSTER_KEYS: usize = 0x78;
const CLUSTER_OFFSET: usize = 0xb8;
pub(crate) const VS_NODE_SIZE: usize = 0x48;

pub(crate) const INDEX_NONE: i32 = 0;
pub(crate) const INDEX_GENERAL: i32 = 1;
pub(crate) const INDEX_FULLTEXT: i32 = 2;

#[allow(improper_ctypes)]
extern "C" {
    #[link_name = "_ZTVN5realm11StringIndexE"]
    static STRING_INDEX_VTABLE: [*const u8; 17];
    #[link_name = "_ZTVN5realm10IndexArrayE"]
    static INDEX_ARRAY_VTABLE: [*const u8; 14];
    #[link_name = "_ZTVN5realm9ArrayBoolE"]
    static ARRAY_BOOL_VTABLE: [*const u8; 0];
}
#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZN5realm11StringIndex11create_nodeERNS_9AllocatorEb"]
    fn string_index_create_node(ret: *mut *mut u8, alloc: *const u8, is_leaf: i32) -> *mut *mut u8;
    #[link_name = "_ZNK5realm7Cluster9init_leafENS_6ColKeyEPNS_12ArrayPayloadE"]
    fn cluster_init_leaf(this: *const u8, col: i64, leaf: *mut u8);
    #[link_name = "_ZNK5realm11ClusterTree8traverseENS_4util11FunctionRefIFNS_15IteratorControlEPKNS_7ClusterEEEE"]
    fn tree_traverse(this: *const u8, fobj: *mut u8, fcb: *const ()) -> bool;
    #[link_name = "_ZN5realm12ArrayPayloadD2Ev"]
    pub(crate) fn array_payload_d2(p: *mut u8);
}

/// `ClusterColumn(const ClusterTree*, ColKey, IndexType)` (24 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ClusterCol {
    tree: *const u8,
    col: i64,
    tokenize: bool,
    full_word: bool,
    _pad: [u8; 6],
}
const _: () = assert!(core::mem::size_of::<ClusterCol>() == L::ClusterColumn_SIZE);
impl ClusterCol {
    pub(crate) fn new(tree: *const u8, col: i64, ty: i32) -> Self {
        let tokenize = ty == INDEX_FULLTEXT;
        ClusterCol { tree, col, tokenize, full_word: tokenize | (col_attrs(col) & ATTR_COLLECTION != 0), _pad: [0; 6] }
    }
}

// StringIndex members.
const SI_TARGET: usize = L::StringIndex_m_target_column;
const SI_ROOT: usize = L::StringIndex_m_root_array;
const SI_ARRAY: usize = L::StringIndex_m_array;

/// `StringIndex(const ClusterColumn&, std::unique_ptr<IndexArray>)` at `p`.
unsafe fn string_index_at(p: *mut u8, col: &ClusterCol, arr: *mut u8) {
    wr(p, 0, (&raw const STRING_INDEX_VTABLE).cast::<u8>().add(0x10));
    wr(p, SI_TARGET, *col);
    wr(p, SI_ROOT, arr);
    wr(p, SI_ARRAY, arr);
}

/// `std::make_unique<StringIndex>(ClusterColumn, Allocator&)`
unsafe fn new_string_index(col: &ClusterCol, alloc: *const u8) -> *mut u8 {
    let p = operator_new(L::StringIndex_SIZE);
    let g = DeleteGuard::new(p, L::StringIndex_SIZE);
    let mut node: *mut u8 = core::ptr::null_mut();
    string_index_create_node(&mut node, alloc, 1);
    g.release();
    string_index_at(p, col, node);
    p
}

/// `std::make_unique<StringIndex>(ref, parent, ndx_in_parent, ClusterColumn, Allocator&)`
unsafe fn new_string_index_from_ref(r: usize, parent: *mut u8, ndx: usize, col: &ClusterCol, alloc: *const u8) -> *mut u8 {
    let p = operator_new(L::StringIndex_SIZE);
    let g = DeleteGuard::new(p, L::StringIndex_SIZE);
    // std::make_unique<IndexArray>(alloc)
    let a = operator_new(L::Array_SIZE);
    g.release();
    let vt = (&raw const INDEX_ARRAY_VTABLE).cast::<u8>();
    crate::abi::array::construct_array_at(a, vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc);
    string_index_at(p, col, a);
    ArrayPtr(a).init_from_ref(r);
    ArrayPtr(a).set_parent(parent, ndx);
    p
}

/// `SearchIndex::refresh_accessor_tree(const ClusterColumn&)` (inline)
unsafe fn index_refresh_accessor_tree(index: *mut u8, col: &ClusterCol) {
    let root: *mut u8 = rd(index, SI_ROOT);
    ArrayPtr(root).init_from_parent();
    wr(index, SI_TARGET, *col);
}

/// `void Table::refresh_index_accessors()`
#[export_name = "_ZN5realm5Table23refresh_index_accessorsEv"]
pub unsafe extern "C-unwind" fn refresh_index_accessors(t: *mut u8) {
    let col_ndx_end = (*vec::<i64>(t, LEAF_NDX2COLKEY)).len();
    super::columns::index_accessors_resize(t, col_ndx_end);
    let acc = &mut *vec::<*mut u8>(t, INDEX_ACCESSORS);
    for col_ndx in 0..col_ndx_end {
        let r = arr(t, INDEX_REFS).get_as_ref(col_ndx);
        if r == 0 {
            let p = acc.get(col_ndx);
            acc.set(col_ndx, core::ptr::null_mut());
            if !p.is_null() {
                virtual_d0(p);
            }
        } else {
            let attr = spec_column_attr(t, leaf_ndx2spec_ndx(t, col_ndx));
            let fulltext = attr & ATTR_FULLTEXT_INDEXED != 0;
            let col_key = leaf_ndx2colkey(t, col_ndx);
            let vcol = ClusterCol::new(t.add(CLUSTERS), col_key, if fulltext { INDEX_FULLTEXT } else { INDEX_GENERAL });
            let p = acc.get(col_ndx);
            if !p.is_null() {
                index_refresh_accessor_tree(p, &vcol);
            } else {
                let n = new_string_index_from_ref(r, arr(t, INDEX_REFS).as_array_parent(), col_ndx, &vcol, t);
                let old = acc.get(col_ndx);
                acc.set(col_ndx, n);
                if !old.is_null() {
                    virtual_d0(old);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// populate_search_index
// ---------------------------------------------------------------------------

/// The leaf types `do_bulk_insert_index<T>` constructs, and where their
/// `ArrayPayload` base sits.
#[derive(Clone, Copy, PartialEq)]
enum BulkLeaf {
    Int,
    IntNull,
    Bool,
    BoolNull,
    String,
    Timestamp,
    ObjectId,
    ObjectIdNull,
    Uuid,
    UuidNull,
    Mixed,
}

struct BulkCtx {
    col_key: i64,
    index: *mut u8,
    payload: *mut u8,
    list: bool,
}

unsafe extern "C-unwind" fn bulk_cb(obj: *mut u8, cluster: *const u8) -> i32 {
    let c = &*(obj as *const BulkCtx);
    cluster_init_leaf(cluster, c.col_key, c.payload);
    let index = c.index;
    let keys = if ArrayPtr(cluster.add(CLUSTER_KEYS) as *mut u8).is_attached() { cluster.add(CLUSTER_KEYS) } else { core::ptr::null() };
    let offset: u64 = rd(cluster, CLUSTER_OFFSET);
    let node_size: unsafe extern "C-unwind" fn(*const u8) -> usize = vslot(cluster, VS_NODE_SIZE);
    let n = node_size(cluster);
    let slot = if c.list { VS_SI_INSERT_BULK_LIST } else { VS_SI_INSERT_BULK };
    // insert_bulk takes the leaf as `ArrayPayload&`, insert_bulk_list as
    // `ArrayInteger&` (the Array base, ahead of the payload).
    let leaf = if c.list { c.payload.sub(L::Array_SIZE) } else { c.payload };
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, u64, usize, *mut u8) = vslot(index, slot);
    f(index, keys, offset, n, leaf);
    0 // IteratorControl::AdvanceToNext
}

unsafe fn do_bulk_insert(t: *mut u8, index: *mut u8, col_key: i64, kind: BulkLeaf, list: bool) {
    let alloc = t as *const u8;
    let mut buf = LeafBuf::new();
    let mut raw = [0u64; 16];
    let rp = raw.as_mut_ptr().cast::<u8>();
    // `LeafType leaf(alloc);`
    let payload = match kind {
        BulkLeaf::Int => buf.construct(Kind::Int, alloc).p.add(L::Array_SIZE),
        BulkLeaf::IntNull => buf.construct(Kind::IntNull, alloc).p.add(L::Array_SIZE),
        BulkLeaf::BoolNull => buf.construct(Kind::BoolNull, alloc).p.add(L::Array_SIZE),
        BulkLeaf::Bool => {
            let vt = (&raw const ARRAY_BOOL_VTABLE).cast::<u8>();
            core::ptr::write_bytes(rp, 0, L::Array_SIZE + 8);
            wr(rp, 0, vt.add(0x10));
            wr(rp, L::Array_ARRAYPARENT_BASE, vt.add(0x68));
            wr(rp, L::Array_SIZE, vt.add(0x98));
            wr(rp, L::Array_m_alloc, alloc);
            rp.add(L::Array_SIZE)
        }
        BulkLeaf::String => buf.construct(Kind::String, alloc).p,
        BulkLeaf::Timestamp => buf.construct(Kind::Timestamp, alloc).p,
        BulkLeaf::Mixed => buf.construct(Kind::Mixed, alloc).p,
        BulkLeaf::ObjectIdNull => buf.construct(Kind::ObjectIdNull, alloc).p,
        BulkLeaf::UuidNull => buf.construct(Kind::UuidNull, alloc).p,
        BulkLeaf::ObjectId | BulkLeaf::Uuid => {
            let vt: *const u8 = if kind == BulkLeaf::ObjectId {
                crate::array_fixed_bytes::object_id::VTABLE.as_ptr().cast()
            } else {
                crate::array_fixed_bytes::uuid::VTABLE.as_ptr().cast()
            };
            core::ptr::write_bytes(rp, 0, 120);
            wr(rp, 0, vt.add(0x10));
            wr(rp, 8, vt.add(0x60));
            wr(rp, 8 + L::Array_ARRAYPARENT_BASE, vt.add(0xa0));
            wr(rp, 8 + L::Array_m_alloc, alloc);
            rp
        }
    };
    let mut ctx = BulkCtx { col_key, index, payload, list };
    tree_traverse(t.add(CLUSTERS), (&raw mut ctx).cast(), bulk_cb as *const ());
    // ~LeafType: the Array-derived leaves and the fixed-bytes leaves end in
    // ~ArrayPayload; the others are destroyed by `buf`.
    match kind {
        BulkLeaf::Int | BulkLeaf::IntNull | BulkLeaf::Bool | BulkLeaf::BoolNull => array_payload_d2(payload),
        BulkLeaf::ObjectId => crate::array_fixed_bytes::object_id::dtor_d1(rp),
        BulkLeaf::Uuid => crate::array_fixed_bytes::uuid::dtor_d1(rp),
        BulkLeaf::ObjectIdNull => crate::array_fixed_bytes::object_id::dtor_d1(payload),
        BulkLeaf::UuidNull => crate::array_fixed_bytes::uuid::dtor_d1(payload),
        _ => {}
    }
}

/// `void Table::populate_search_index(ColKey)`
#[export_name = "_ZN5realm5Table21populate_search_indexENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn populate_search_index(t: *mut u8, col_key: i64) {
    let col_ndx = col_index(col_key);
    let index = (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(col_ndx);
    let nullable = col_attrs(col_key) & ATTR_NULLABLE != 0;
    let kind = match col_type(col_key) {
        COL_TYPE_INT => {
            if nullable {
                BulkLeaf::IntNull
            } else {
                BulkLeaf::Int
            }
        }
        COL_TYPE_BOOL => {
            if nullable {
                BulkLeaf::BoolNull
            } else {
                BulkLeaf::Bool
            }
        }
        COL_TYPE_STRING => {
            if col_attrs(col_key) & ATTR_LIST != 0 {
                do_bulk_insert(t, index, col_key, BulkLeaf::Int, true);
                return;
            }
            BulkLeaf::String
        }
        COL_TYPE_TIMESTAMP => BulkLeaf::Timestamp,
        COL_TYPE_OBJECTID => {
            if nullable {
                BulkLeaf::ObjectIdNull
            } else {
                BulkLeaf::ObjectId
            }
        }
        COL_TYPE_UUID => {
            if nullable {
                BulkLeaf::UuidNull
            } else {
                BulkLeaf::Uuid
            }
        }
        COL_TYPE_MIXED => BulkLeaf::Mixed,
        _ => assert_release_failed(b"Assertion failed: false && \"Data type does not support search index\"\0", 763),
    };
    do_bulk_insert(t, index, col_key, kind, false);
}

// ---------------------------------------------------------------------------
// Index maintenance on object changes
// ---------------------------------------------------------------------------

/// `void Table::erase_from_search_indexes(ObjKey)`
#[export_name = "_ZN5realm5Table25erase_from_search_indexesENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn erase_from_search_indexes(t: *mut u8, key: i64) {
    if key <= -2 {
        return;
    }
    let acc = &*vec::<*mut u8>(t, INDEX_ACCESSORS);
    let mut p = acc.b;
    while p != acc.e {
        let index = *p;
        if !index.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8, i64) = vslot(index, VS_SI_ERASE);
            f(index, key);
        }
        p = p.add(1);
    }
}

/// `SearchIndex::insert(ObjKey, const Mixed&)`
#[inline]
pub(crate) unsafe fn index_insert(index: *mut u8, key: i64, v: &Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, i64, *const Mixed) = vslot(index, VS_SI_INSERT);
    f(index, key, v)
}

#[inline]
pub(crate) fn mixed_of(dt: i32, w0: u64, w1: u64) -> Mixed {
    Mixed { m_type: (dt + 1) as u32, _pad: 0, w: [w0, w1] }
}
pub(crate) const MIXED_NULL: Mixed = Mixed { m_type: 0, _pad: 0, w: [0, 0] };

/// `FieldValue` {ColKey, Mixed, bool} (40 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct FieldValue {
    pub(crate) col_key: i64,
    pub(crate) value: Mixed,
    pub(crate) is_default: bool,
    _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<FieldValue>() == 40);
impl FieldValue {
    pub(crate) fn new(col_key: i64, value: Mixed, is_default: bool) -> FieldValue {
        FieldValue { col_key, value, is_default, _pad: [0; 7] }
    }
}

static EMPTY_STR: [u8; 1] = [0];

/// `void Table::update_indexes(ObjKey, const FieldValues&)`
#[export_name = "_ZN5realm5Table14update_indexesENS_6ObjKeyERKNS_11FieldValuesE"]
pub unsafe extern "C-unwind" fn update_indexes(t: *mut u8, key: i64, values: *const Vec3<FieldValue>) {
    if key <= -2 {
        return;
    }
    let sz = (*vec::<*mut u8>(t, INDEX_ACCESSORS)).len();
    let vals = &*values;
    let mut value = vals.b;
    for column_ndx in 0..sz {
        let mut init_value = MIXED_NULL;
        if value != vals.e && col_index((*value).col_key) == column_ndx {
            init_value = (*value).value;
            value = value.add(1);
        }
        let index = (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(column_ndx);
        if index.is_null() {
            continue;
        }
        let col_key = leaf_ndx2colkey(t, column_ndx);
        if col_attrs(col_key) & ATTR_COLLECTION != 0 {
            continue;
        }
        let nullable = col_attrs(col_key) & ATTR_NULLABLE != 0;
        let null = init_value.m_type == 0;
        let v = match col_type(col_key) {
            // ArrayIntNull::default_value(nullable): std::optional<int64_t>
            COL_TYPE_INT => {
                if null {
                    if nullable {
                        MIXED_NULL
                    } else {
                        mixed_of(COL_TYPE_INT, 0, 0)
                    }
                } else {
                    mixed_of(COL_TYPE_INT, init_value.w[0], 0)
                }
            }
            COL_TYPE_BOOL => {
                if null {
                    if nullable {
                        MIXED_NULL
                    } else {
                        mixed_of(COL_TYPE_BOOL, 0, 0)
                    }
                } else {
                    mixed_of(COL_TYPE_BOOL, (init_value.w[0] as u8 != 0) as u64, 0)
                }
            }
            // ArrayString::default_value(nullable): StringData() or "".
            COL_TYPE_STRING => {
                if null {
                    if nullable {
                        MIXED_NULL
                    } else {
                        mixed_of(COL_TYPE_STRING, EMPTY_STR.as_ptr() as u64, 0)
                    }
                } else if init_value.w[0] == 0 {
                    MIXED_NULL
                } else {
                    mixed_of(COL_TYPE_STRING, init_value.w[0], init_value.w[1])
                }
            }
            // ArrayTimestamp::default_value(nullable): Timestamp{} or Timestamp(0, 0).
            COL_TYPE_TIMESTAMP => {
                if null {
                    if nullable {
                        MIXED_NULL
                    } else {
                        mixed_of(COL_TYPE_TIMESTAMP, 0, 0)
                    }
                } else {
                    init_value
                }
            }
            COL_TYPE_OBJECTID => {
                if null {
                    if nullable {
                        MIXED_NULL
                    } else {
                        mixed_of(COL_TYPE_OBJECTID, 0, 0)
                    }
                } else {
                    init_value
                }
            }
            COL_TYPE_MIXED => init_value,
            COL_TYPE_UUID => {
                if null {
                    if nullable {
                        MIXED_NULL
                    } else {
                        mixed_of(COL_TYPE_UUID, 0, 0)
                    }
                } else {
                    init_value
                }
            }
            _ => unreachable_code(855),
        };
        index_insert(index, key, &v);
    }
}

/// `void Table::clear_indexes()`
#[export_name = "_ZN5realm5Table13clear_indexesEv"]
pub unsafe extern "C-unwind" fn clear_indexes(t: *mut u8) {
    let acc = &*vec::<*mut u8>(t, INDEX_ACCESSORS);
    let mut p = acc.b;
    while p != acc.e {
        let index = *p;
        if !index.is_null() {
            let f: unsafe extern "C-unwind" fn(*mut u8) = vslot(index, VS_SI_CLEAR);
            f(index);
        }
        p = p.add(1);
    }
}

/// `StringData Table::get_column_name(ColKey) const` (inline)
pub(crate) unsafe fn get_column_name(t: *const u8, col_key: i64) -> StringData {
    crate::array_string_short::get(t.add(SPEC_NAMES), colkey2spec_ndx(t, col_key))
}

/// `StringIndex::type_supported(DataType)`
fn type_supported(ty: i32) -> bool {
    matches!(ty, COL_TYPE_INT | COL_TYPE_STRING | COL_TYPE_BOOL | COL_TYPE_TIMESTAMP | COL_TYPE_OBJECTID | COL_TYPE_MIXED | COL_TYPE_UUID)
}

/// `void Table::do_add_search_index(ColKey, IndexType)`
#[export_name = "_ZN5realm5Table19do_add_search_indexENS_6ColKeyENS_9IndexTypeE"]
pub unsafe extern "C-unwind" fn do_add_search_index(t: *mut u8, col_key: i64, ty: i32) {
    let column_ndx = col_index(col_key);
    let acc = vec::<*mut u8>(t, INDEX_ACCESSORS);
    if !(*acc).get(column_ndx).is_null() {
        return;
    }
    let ct = col_type(col_key);
    let coll = col_attrs(col_key) & ATTR_COLLECTION != 0;
    let list = col_attrs(col_key) & ATTR_LIST != 0;
    if !type_supported(ct) || (coll && !(list && ct == COL_TYPE_STRING)) || (ty == INDEX_FULLTEXT && ct != COL_TYPE_STRING) {
        let name = get_column_name(t, col_key);
        let args: [Printable; 1] = [p_bytes(core::slice::from_raw_parts(name.data, name.size))];
        throw_illegal_operation_fmt(c"Index not supported for this property: %1", &args);
    }
    let vcol = ClusterCol::new(t.add(CLUSTERS), col_key, ty);
    let n = new_string_index(&vcol, t);
    let old = (*acc).get(column_ndx);
    (*acc).set(column_ndx, n);
    if !old.is_null() {
        virtual_d0(old);
    }
    let index = (*acc).get(column_ndx);
    let root: *mut u8 = rd(index, SI_ROOT);
    ArrayPtr(root).set_parent(arr(t, INDEX_REFS).as_array_parent(), column_ndx);
    arr(t, INDEX_REFS).set(column_ndx, ArrayPtr(root).r#ref() as i64);
    populate_search_index(t, col_key);
}

/// `throw InvalidColumnKey(msg)`
#[cold]
pub(crate) unsafe fn throw_invalid_column_key(msg: &[u8]) -> ! {
    use crate::exceptions::InvalidColumnKey as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        T::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    crate::exceptions::invalid_argument_c1(e, crate::error_codes::code::InvalidProperty, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = (T::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(T::TI.as_ptr().cast(), d1)
}

/// `Spec::set_column_attr(size_t, ColumnAttrMask)` (inline)
#[inline]
pub(crate) unsafe fn spec_set_column_attr(t: *mut u8, spec_ndx: usize, attr: u32) {
    arr(t, SPEC_ATTR).set(spec_ndx, attr as i64);
}

/// `void Table::add_search_index(ColKey, IndexType)`
#[export_name = "_ZN5realm5Table16add_search_indexENS_6ColKeyENS_9IndexTypeE"]
pub unsafe extern "C-unwind" fn add_search_index(t: *mut u8, col_key: i64, ty: i32) {
    check_column(t, col_key);
    let spec_ndx = leaf_ndx2spec_ndx(t, col_index(col_key));
    let mut attr = spec_column_attr(t, spec_ndx);
    if col_key == rd::<i64>(t, PRIMARY_KEY_COL) && ty == INDEX_FULLTEXT {
        throw_invalid_column_key(b"primary key cannot have a full text index");
    }
    match ty {
        INDEX_NONE => {
            remove_search_index(t, col_key);
            return;
        }
        INDEX_FULLTEXT => {
            if attr & ATTR_FULLTEXT_INDEXED != 0 {
                return;
            }
            if attr & ATTR_INDEXED != 0 {
                remove_search_index(t, col_key);
            }
        }
        INDEX_GENERAL => {
            if attr & ATTR_INDEXED != 0 {
                return;
            }
            if attr & ATTR_FULLTEXT_INDEXED != 0 {
                remove_search_index(t, col_key);
            }
        }
        _ => {}
    }
    do_add_search_index(t, col_key, ty);
    attr |= if ty == INDEX_FULLTEXT { ATTR_FULLTEXT_INDEXED } else { ATTR_INDEXED };
    spec_set_column_attr(t, spec_ndx, attr);
}

/// `void Table::remove_search_index(ColKey)`
#[export_name = "_ZN5realm5Table19remove_search_indexENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn remove_search_index(t: *mut u8, col_key: i64) {
    check_column(t, col_key);
    let column_ndx = col_index(col_key);
    let acc = &mut *vec::<*mut u8>(t, INDEX_ACCESSORS);
    let index = acc.get(column_ndx);
    if index.is_null() {
        return;
    }
    // index->destroy(): m_root_array->destroy_deep()
    ArrayPtr(rd::<*mut u8>(index, SI_ROOT)).destroy_deep();
    acc.set(column_ndx, core::ptr::null_mut());
    virtual_d0(index);
    arr(t, INDEX_REFS).set(column_ndx, 0);
    let spec_ndx = leaf_ndx2spec_ndx(t, column_ndx);
    let attr = spec_column_attr(t, spec_ndx) & !(ATTR_INDEXED | ATTR_FULLTEXT_INDEXED);
    spec_set_column_attr(t, spec_ndx, attr);
}

/// `bool Table::is_enumerated(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table13is_enumeratedENS_6ColKeyE"]
pub unsafe extern "C" fn is_enumerated(t: *const u8, col_key: i64) -> bool {
    crate::spec::is_string_enum_type(t.add(SPEC), colkey2spec_ndx(t, col_key))
}

/// `IndexType Table::search_index_type(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table17search_index_typeENS_6ColKeyE"]
pub unsafe extern "C" fn search_index_type(t: *const u8, col_key: i64) -> i32 {
    let idx = col_index(col_key);
    if !(*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(idx).is_null() {
        let attr = spec_column_attr(t, leaf_ndx2spec_ndx(t, idx));
        return if attr & ATTR_FULLTEXT_INDEXED != 0 { INDEX_FULLTEXT } else { INDEX_GENERAL };
    }
    INDEX_NONE
}

/// `SearchIndex* Table::get_search_index(ColKey) const noexcept`
#[export_name = "_ZNK5realm5Table16get_search_indexENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_search_index(t: *const u8, col: i64) -> *mut u8 {
    check_column(t, col);
    (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(col_index(col))
}

/// `StringIndex* Table::get_string_index(ColKey) const noexcept`: the
/// `dynamic_cast` always succeeds (every accessor is a `StringIndex`).
#[export_name = "_ZNK5realm5Table16get_string_indexENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_string_index(t: *const u8, col: i64) -> *mut u8 {
    check_column(t, col);
    (*vec::<*mut u8>(t, INDEX_ACCESSORS)).get(col_index(col))
}
