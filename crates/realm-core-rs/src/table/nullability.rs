//! `Table::set_nullability`, `convert_column` and the
//! `change_nullability(_list)<F, T>` instantiations it dispatches to.
//!
//! Each conversion walks the clusters with `ClusterTree::update`, reading
//! the old column's leaf and writing the new one with the same leaf setters
//! the C++ instantiations call (out of line or inlined), in the same order.

use super::columns::{do_insert_root_column, erase_root_column, generate_col_key, remove_column, vslot};
use super::index::{do_add_search_index, get_column_name, search_index_type, INDEX_NONE};
use super::objects::{do_set_primary_key_column, get_name, throw_runtime_error_fmt};
use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_mixed::Mixed;
use crate::cluster::cluster_init_leaf;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::collection_parent::elem::{self as el, Elem};
use crate::db::{p_bytes, Printable};

const PAYLOAD_GET_ANY: usize = 0x20;
const TREE_D1: usize = 0;
const NODE_GET_REF: usize = 0x20;

#[allow(improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZN5realm11ClusterTree6updateENS_4util11FunctionRefIFvPNS_7ClusterEEEE"]
    fn tree_update(tree: *mut u8, obj: *mut u8, cb: *const ());
}

fn p_sd(s: StringData) -> Printable {
    unsafe { p_bytes(core::slice::from_raw_parts(s.data, s.size)) }
}

/// `throw RuntimeError(BrokenInvariant, util::format(msg, get_name(), get_column_name(key_from)))`
#[cold]
unsafe fn throw_has_nulls(t: *const u8, key_from: i64, list: bool) -> ! {
    // GCC evaluates the arguments right to left.
    let col = get_column_name(t, key_from);
    let name = get_name(t);
    let fmt = if list {
        c"Objects in '%1' has null value(s) in list property '%2'"
    } else {
        c"Objects in '%1' has null value(s) in property '%2'"
    };
    throw_runtime_error_fmt(crate::error_codes::code::BrokenInvariant, fmt, &[p_sd(name), p_sd(col)])
}

// ---------------------------------------------------------------------------
// Scalar columns
// ---------------------------------------------------------------------------

/// The `cluster_leaf_type`s involved.
#[derive(Clone, Copy, PartialEq)]
enum LK {
    Int,
    IntNull,
    Float,
    Double,
    BoolNull,
    String,
    Binary,
    Timestamp,
    Decimal,
    ObjectId,
    ObjectIdNull,
    Uuid,
    UuidNull,
}

/// A leaf accessor on the stack: `obj` is the object (`this` of its
/// members), `payload` its `ArrayPayload` base, `base` its first `Array`.
struct LeafObj {
    buf: LeafBuf,
    raw: [u64; 16],
    kind: LK,
    obj: *mut u8,
    payload: *mut u8,
    base: ArrayPtr,
}

impl LeafObj {
    /// Constructed in place: `self` must not move afterwards (boxed by the
    /// caller's stack slot).
    unsafe fn init(&mut self, kind: LK, alloc: *const u8) {
        self.kind = kind;
        let rp = self.raw.as_mut_ptr().cast::<u8>();
        let (obj, payload) = match kind {
            LK::Int => {
                let p = self.buf.construct(Kind::Int, alloc).p;
                (p, p.add(L::Array_SIZE))
            }
            LK::IntNull => {
                let p = self.buf.construct(Kind::IntNull, alloc).p;
                (p, p.add(L::Array_SIZE))
            }
            LK::BoolNull => {
                let p = self.buf.construct(Kind::BoolNull, alloc).p;
                (p, p.add(L::Array_SIZE))
            }
            LK::Float | LK::Double => {
                let p = self.buf.construct(if kind == LK::Float { Kind::Float } else { Kind::Double }, alloc).p;
                (p, p.add(L::Node_SIZE))
            }
            LK::String => (self.buf.construct(Kind::String, alloc).p, core::ptr::null_mut()),
            LK::Binary => (self.buf.construct(Kind::Binary, alloc).p, core::ptr::null_mut()),
            LK::Timestamp => (self.buf.construct(Kind::Timestamp, alloc).p, core::ptr::null_mut()),
            LK::Decimal => (self.buf.construct(Kind::Decimal, alloc).p, core::ptr::null_mut()),
            LK::ObjectIdNull => (self.buf.construct(Kind::ObjectIdNull, alloc).p, core::ptr::null_mut()),
            LK::UuidNull => (self.buf.construct(Kind::UuidNull, alloc).p, core::ptr::null_mut()),
            LK::ObjectId | LK::Uuid => {
                let vt: *const u8 = if kind == LK::ObjectId {
                    crate::array_fixed_bytes::object_id::VTABLE.as_ptr().cast()
                } else {
                    crate::array_fixed_bytes::uuid::VTABLE.as_ptr().cast()
                };
                core::ptr::write_bytes(rp, 0, 120);
                wr(rp, 0, vt.add(0x10));
                wr(rp, 8, vt.add(0x60));
                wr(rp, 8 + L::Array_ARRAYPARENT_BASE, vt.add(0xa0));
                wr(rp, 8 + L::Array_m_alloc, alloc);
                (rp, core::ptr::null_mut())
            }
        };
        self.obj = obj;
        // The payload-first leaves have their ArrayPayload at the object.
        self.payload = if payload.is_null() { obj } else { payload };
        self.base = match kind {
            LK::Int | LK::IntNull | LK::BoolNull | LK::Float | LK::Double => ArrayPtr(obj),
            _ => ArrayPtr(obj.add(8)),
        };
    }

    unsafe fn get_any(&self, i: usize) -> Mixed {
        let mut m = super::index::MIXED_NULL;
        let f: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed = vslot(self.payload, PAYLOAD_GET_ANY);
        f(&mut m, self.payload, i);
        m
    }
}

impl Drop for LeafObj {
    fn drop(&mut self) {
        unsafe {
            match self.kind {
                LK::Int | LK::IntNull | LK::BoolNull | LK::Float | LK::Double => super::index::array_payload_d2(self.payload),
                LK::ObjectId => crate::array_fixed_bytes::object_id::dtor_d1(self.obj),
                LK::Uuid => crate::array_fixed_bytes::uuid::dtor_d1(self.obj),
                LK::ObjectIdNull => crate::array_fixed_bytes::object_id::dtor_d1(self.obj),
                LK::UuidNull => crate::array_fixed_bytes::uuid::dtor_d1(self.obj),
                _ => {} // `buf` runs the class destructor
            }
        }
    }
}

fn new_leaf() -> LeafObj {
    LeafObj {
        buf: LeafBuf::new(),
        raw: [0; 16],
        kind: LK::Int,
        obj: core::ptr::null_mut(),
        payload: core::ptr::null_mut(),
        base: ArrayPtr(core::ptr::null_mut()),
    }
}

/// A value moving between the leaves: the Mixed of `get_any`, or the raw
/// bits of a float/double element.
#[derive(Clone, Copy)]
enum Val {
    M(Mixed),
    Raw(u64),
}

/// `from_arr.is_null(i)` and `remove_optional(from_arr.get(i))`.
unsafe fn read(from: &LeafObj, i: usize) -> (bool, Val) {
    match from.kind {
        LK::Float => {
            let bits = *(from.base.data() as *const u32).add(i);
            (bits == 0x7fc0_00aa, Val::Raw(bits as u64))
        }
        LK::Double => {
            let bits = *(from.base.data() as *const u64).add(i);
            (bits == 0x7ff8_0000_0000_00aa, Val::Raw(bits))
        }
        _ => {
            let m = from.get_any(i);
            (m.m_type == 0, Val::M(m))
        }
    }
}

/// `to_arr.set(i, v)`
unsafe fn write(to: &LeafObj, i: usize, v: Val) {
    let m = match v {
        Val::M(m) => m,
        Val::Raw(bits) => {
            to.base.copy_on_write();
            if to.kind == LK::Float {
                *(to.base.data() as *mut u32).add(i) = bits as u32;
            } else {
                *(to.base.data() as *mut u64).add(i) = bits;
            }
            return;
        }
    };
    match to.kind {
        LK::Int => to.base.set(i, m.w[0] as i64),
        LK::IntNull => {
            crate::array_integer::avoid_null_collision(to.obj, m.w[0] as i64);
            to.base.set(i + 1, m.w[0] as i64);
        }
        LK::BoolNull => to.base.set(i, (m.w[0] & 0xff != 0) as i64),
        LK::String => crate::array_string::set(to.obj, i, StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }),
        LK::Binary => crate::array_binary::set(to.obj, i, core::mem::transmute::<[u64; 2], crate::array_blob::BinaryData>(m.w)),
        LK::Timestamp => crate::array_timestamp::set(to.obj, i, core::mem::transmute::<[u64; 2], crate::array_timestamp::Timestamp>(m.w)),
        LK::Decimal => crate::array_decimal128::set(to.obj, i, Decimal128 { w: m.w }),
        LK::ObjectId | LK::ObjectIdNull => crate::array_fixed_bytes::object_id::set(to.obj, i, m.w.as_ptr().cast()),
        LK::Uuid | LK::UuidNull => crate::array_fixed_bytes::uuid::set(to.obj, i, m.w.as_ptr().cast()),
        LK::Float | LK::Double => unreachable_code(0),
    }
}

/// `ColumnTypeTraits<T>::cluster_leaf_type::default_value(false)`
unsafe fn default_value(to: LK) -> Val {
    let zero = Mixed { m_type: 1, _pad: 0, w: [0, 0] };
    match to {
        LK::Float | LK::Double => Val::Raw(0),
        LK::String | LK::Binary => Val::M(Mixed { m_type: 1, _pad: 0, w: [b"\0".as_ptr() as u64, 0] }),
        LK::Decimal => {
            let mut d = Decimal128 { w: [0, 0] };
            crate::decimal128::ctor_int(&mut d, 0);
            Val::M(Mixed { m_type: 1, _pad: 0, w: d.w })
        }
        // Int, BoolNull (false), Timestamp(0, 0), ObjectId(), UUID()
        _ => Val::M(zero),
    }
}

struct ScalarCtx {
    t: *const u8,
    from_kind: LK,
    to_kind: LK,
    key_from: i64,
    key_to: i64,
    from_nullability: bool,
    throw_on_null: bool,
}

unsafe extern "C-unwind" fn scalar_cb(obj: *mut u8, cluster: *mut u8) {
    let c = &*(obj as *const ScalarCtx);
    let node_size: unsafe extern "C-unwind" fn(*const u8) -> usize = vslot(cluster, super::index::VS_NODE_SIZE);
    let sz = node_size(cluster);
    let mut from = new_leaf();
    from.init(c.from_kind, c.t);
    let mut to = new_leaf();
    to.init(c.to_kind, c.t);
    cluster_init_leaf(cluster, c.key_from, from.payload);
    cluster_init_leaf(cluster, c.key_to, to.payload);
    for i in 0..sz {
        let (null, v) = read(&from, i);
        if c.from_nullability && null {
            if c.throw_on_null {
                throw_has_nulls(c.t, c.key_from, false);
            }
            write(&to, i, default_value(c.to_kind));
        } else {
            write(&to, i, v);
        }
    }
    // ~to_arr, ~from_arr
}

/// `void Table::change_nullability<F, T>(ColKey, ColKey, bool)`
unsafe fn change_nullability(t: *mut u8, from_kind: LK, to_kind: LK, key_from: i64, key_to: i64, throw_on_null: bool) {
    let mut ctx = ScalarCtx {
        t,
        from_kind,
        to_kind,
        key_from,
        key_to,
        from_nullability: col_attrs(key_from) & ATTR_NULLABLE != 0,
        throw_on_null,
    };
    tree_update(t.add(CLUSTERS), (&raw mut ctx).cast(), scalar_cb as *const ());
}

// ---------------------------------------------------------------------------
// List columns
// ---------------------------------------------------------------------------

/// A `BPlusTree<T>` on the stack, destroyed with its (virtual) destructor.
pub(crate) struct StackTree {
    buf: [u64; 0x250 / 8],
}
impl StackTree {
    pub(crate) fn new() -> Self {
        StackTree { buf: [0; 0x250 / 8] }
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for StackTree {
    fn drop(&mut self) {
        unsafe {
            let p = self.p();
            let f: unsafe extern "C-unwind" fn(*mut u8) = vslot(p, TREE_D1);
            f(p)
        }
    }
}
/// `BPlusTree<E>(alloc)` in place: the tree points into itself, so it is
/// never moved once constructed.
pub(crate) unsafe fn construct_tree<E: Elem>(s: &mut StackTree, alloc: *mut u8) {
    const { assert!(E::TREE_SIZE <= 0x250) };
    crate::collection_parent::set_t::construct_tree::<E>(s.p(), alloc);
}

/// `aggregate_operations::valid_for_agg(v)` for the list element types.
trait Valid: Elem {
    fn valid(v: &Self::V) -> bool;
}
macro_rules! valid_by_null {
    ($($e:ty),*) => {$(
        impl Valid for $e {
            fn valid(v: &Self::V) -> bool {
                !<$e as Elem>::is_null(v)
            }
        }
    )*};
}
valid_by_null!(el::I64, el::OptI64E, el::OptBoolE, el::StrE, el::BinE, el::TsE, el::OidE, el::OptOidE, el::UuidE, el::OptUuidE);
impl Valid for el::F32 {
    fn valid(v: &f32) -> bool {
        v.to_bits() != 0x7fc0_00aa && !v.is_nan()
    }
}
impl Valid for el::F64 {
    fn valid(v: &f64) -> bool {
        v.to_bits() != 0x7ff8_0000_0000_00aa && !v.is_nan()
    }
}
impl Valid for el::Dec {
    fn valid(v: &Decimal128) -> bool {
        unsafe { !crate::decimal128::is_null(v) && !crate::decimal128::is_nan(v) }
    }
}

struct ListCtx<EF: Elem, ET: Elem> {
    t: *mut u8,
    key_from: i64,
    key_to: i64,
    from_nullability: bool,
    throw_on_null: bool,
    conv: fn(EF::V) -> ET::V,
}

unsafe extern "C-unwind" fn list_cb<EF: Valid, ET: Elem>(obj: *mut u8, cluster: *mut u8) {
    let c = &*(obj as *const ListCtx<EF, ET>);
    let t = c.t;
    let node_size: unsafe extern "C-unwind" fn(*const u8) -> usize = vslot(cluster, super::index::VS_NODE_SIZE);
    let sz = node_size(cluster);
    let mut from = new_leaf();
    from.init(LK::Int, t);
    let mut to = new_leaf();
    to.init(LK::Int, t);
    cluster_init_leaf(cluster, c.key_from, from.payload);
    cluster_init_leaf(cluster, c.key_to, to.payload);
    for i in 0..sz {
        let ref_from = from.base.get(i) as usize;
        if ref_from != 0 {
            let mut from_list = StackTree { buf: [0; 0x250 / 8] };
            construct_tree::<EF>(&mut from_list, t);
            let mut to_list = StackTree { buf: [0; 0x250 / 8] };
            construct_tree::<ET>(&mut to_list, t);
            crate::bplustree::base_init_from_ref(from_list.p(), ref_from);
            crate::bplustree::base_create(to_list.p());
            let n: usize = rd(from_list.p(), L::BPlusTreeBase_m_size);
            for j in 0..n {
                let v = EF::get_uncached(from_list.p(), j);
                let out = if !c.from_nullability || EF::valid(&v) {
                    (c.conv)(v)
                } else {
                    if c.throw_on_null {
                        throw_has_nulls(t, c.key_from, true);
                    }
                    ET::default_value(false)
                };
                // to_list.add(value): insert at m_size, then ++m_size.
                let tp = to_list.p();
                let size: usize = rd(tp, L::BPlusTreeBase_m_size);
                let mut lambda = out;
                crate::bplustree::base_bptree_insert(tp, size, crate::bplustree::FRef::new((&raw mut lambda).cast(), ET::insert_fun()));
                wr(tp, L::BPlusTreeBase_m_size, size + 1);
            }
            let root: *mut u8 = rd(to_list.p(), L::BPlusTreeBase_m_root);
            let get_ref: unsafe extern "C-unwind" fn(*const u8) -> usize = vslot(root, NODE_GET_REF);
            to.base.set(i, get_ref(root) as i64);
            // ~to_list, ~from_list (reverse declaration order)
        }
    }
    // ~to_arr, ~from_arr
}

unsafe fn change_nullability_list<EF: Valid, ET: Elem>(t: *mut u8, key_from: i64, key_to: i64, throw_on_null: bool, conv: fn(EF::V) -> ET::V) {
    let mut ctx = ListCtx::<EF, ET> {
        t,
        key_from,
        key_to,
        from_nullability: col_attrs(key_from) & ATTR_NULLABLE != 0,
        throw_on_null,
        conv,
    };
    tree_update(t.add(CLUSTERS), (&raw mut ctx).cast(), list_cb::<EF, ET> as *const ());
}

fn same<T>(v: T) -> T {
    v
}

// ---------------------------------------------------------------------------
// convert_column, set_nullability
// ---------------------------------------------------------------------------

/// `void Table::convert_column(ColKey, ColKey, bool)`
#[export_name = "_ZN5realm5Table14convert_columnENS_6ColKeyES1_b"]
pub unsafe extern "C-unwind" fn convert_column(t: *mut u8, from: i64, to: i64, throw_on_null: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let throw_on_null: bool = throw_on_null as u8 != 0;
    let type_id = col_type(from);
    let nullable = col_attrs(from) & ATTR_NULLABLE != 0;
    if col_attrs(from) & ATTR_LIST != 0 {
        match type_id {
            COL_TYPE_INT => {
                if nullable {
                    change_nullability_list::<el::OptI64E, el::I64>(t, from, to, throw_on_null, |v| v.v);
                } else {
                    change_nullability_list::<el::I64, el::OptI64E>(t, from, to, throw_on_null, |v| el::OptI64 { v, e: true });
                }
            }
            COL_TYPE_FLOAT => change_nullability_list::<el::F32, el::F32>(t, from, to, throw_on_null, same),
            COL_TYPE_DOUBLE => change_nullability_list::<el::F64, el::F64>(t, from, to, throw_on_null, same),
            COL_TYPE_BOOL => change_nullability_list::<el::OptBoolE, el::OptBoolE>(t, from, to, throw_on_null, same),
            COL_TYPE_STRING => change_nullability_list::<el::StrE, el::StrE>(t, from, to, throw_on_null, same),
            COL_TYPE_BINARY => change_nullability_list::<el::BinE, el::BinE>(t, from, to, throw_on_null, same),
            COL_TYPE_TIMESTAMP => change_nullability_list::<el::TsE, el::TsE>(t, from, to, throw_on_null, same),
            COL_TYPE_OBJECTID => {
                if nullable {
                    change_nullability_list::<el::OptOidE, el::OidE>(t, from, to, throw_on_null, |v| v.v);
                } else {
                    change_nullability_list::<el::OidE, el::OptOidE>(t, from, to, throw_on_null, |v| el::OptOid { v, e: true });
                }
            }
            COL_TYPE_DECIMAL => change_nullability_list::<el::Dec, el::Dec>(t, from, to, throw_on_null, same),
            COL_TYPE_UUID => {
                if nullable {
                    change_nullability_list::<el::OptUuidE, el::UuidE>(t, from, to, throw_on_null, |v| v.v);
                } else {
                    change_nullability_list::<el::UuidE, el::OptUuidE>(t, from, to, throw_on_null, |v| el::OptUuid { v, e: true });
                }
            }
            COL_TYPE_LINK | COL_TYPE_TYPEDLINK | COL_TYPE_MIXED => unreachable_code(3133),
            _ => {}
        }
    } else {
        let pair = match type_id {
            COL_TYPE_INT => {
                if nullable {
                    (LK::IntNull, LK::Int)
                } else {
                    (LK::Int, LK::IntNull)
                }
            }
            COL_TYPE_FLOAT => (LK::Float, LK::Float),
            COL_TYPE_DOUBLE => (LK::Double, LK::Double),
            COL_TYPE_BOOL => (LK::BoolNull, LK::BoolNull),
            COL_TYPE_STRING => (LK::String, LK::String),
            COL_TYPE_BINARY => (LK::Binary, LK::Binary),
            COL_TYPE_TIMESTAMP => (LK::Timestamp, LK::Timestamp),
            COL_TYPE_OBJECTID => {
                if nullable {
                    (LK::ObjectIdNull, LK::ObjectId)
                } else {
                    (LK::ObjectId, LK::ObjectIdNull)
                }
            }
            COL_TYPE_DECIMAL => (LK::Decimal, LK::Decimal),
            COL_TYPE_UUID => {
                if nullable {
                    (LK::UuidNull, LK::Uuid)
                } else {
                    (LK::Uuid, LK::UuidNull)
                }
            }
            COL_TYPE_LINK | COL_TYPE_TYPEDLINK | COL_TYPE_MIXED => unreachable_code(3196),
            _ => return,
        };
        change_nullability(t, pair.0, pair.1, from, to, throw_on_null);
    }
}

/// `ColKey Table::set_nullability(ColKey, bool, bool)`
#[export_name = "_ZN5realm5Table15set_nullabilityENS_6ColKeyEbb"]
pub unsafe extern "C-unwind" fn set_nullability(t: *mut u8, col_key: i64, nullable: u32, throw_on_null: u32) -> i64 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let nullable: bool = nullable as u8 != 0;
    let throw_on_null: bool = throw_on_null as u8 != 0;
    if (col_attrs(col_key) & ATTR_NULLABLE != 0) == nullable {
        return col_key;
    }
    check_column(t, col_key);
    let index_type = search_index_type(t, col_key);
    // std::string column_name(get_column_name(col_key))
    let mut column_name = crate::db::LocalString::from_bytes({ let n = get_column_name(t, col_key); core::slice::from_raw_parts(n.data, n.size) });
    let ty = col_type(col_key);
    let mut attr = col_attrs(col_key);
    let is_pk_col = col_key == rd::<i64>(t, PRIMARY_KEY_COL);
    if nullable {
        attr |= ATTR_NULLABLE;
    } else {
        attr &= !ATTR_NULLABLE;
    }
    let new_col = generate_col_key(t, ty, attr);
    do_insert_root_column(t, new_col, ty, StringData { data: b"__temporary\0".as_ptr(), size: 11 }, 0);

    // try { convert_column(...) } catch (...) { remove_column(new_col); throw; }
    struct Undo(*mut u8, i64, bool);
    impl Drop for Undo {
        fn drop(&mut self) {
            if self.2 {
                unsafe { remove_column(self.0, self.1) }
            }
        }
    }
    let mut undo = Undo(t, new_col, true);
    convert_column(t, col_key, new_col, (throw_on_null) as u32);
    undo.2 = false;

    if is_pk_col {
        do_set_primary_key_column(t, if nullable { new_col } else { COLKEY_NULL });
    }
    erase_root_column(t, col_key);
    // m_spec.rename_column(colkey2spec_ndx(new_col), column_name)
    let b = column_name.bytes();
    array_string_short_set(t.add(SPEC_NAMES), colkey2spec_ndx(t, new_col), StringData { data: b.as_ptr(), size: b.len() });
    if index_type != INDEX_NONE {
        do_add_search_index(t, new_col, index_type);
    }
    column_name.destroy();
    new_col
}

#[allow(dead_code)]
fn _vfn(_: *const u8) {
    let _ = vfn;
}
