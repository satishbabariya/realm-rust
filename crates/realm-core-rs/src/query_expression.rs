//! Port of `realm/query_expression.cpp`: the out-of-line members of the
//! query expression tree (`LinkMap`, `Columns<Link>`, `LinkCount`,
//! `ColumnListBase`, `Columns<Dictionary>`, `ColumnDictionaryKeys`,
//! `DictionarySize`, `Columns<StringData>::fulltext`), plus every
//! header-inline member, vtable and typeinfo whose only linked definer was
//! query_expression.o: `ValueBase`, `Value<int64_t>`, `SizeOperator<int64_t>`,
//! `ColumnsCollection<Mixed>`, `ColumnListSize<Mixed>`,
//! `ColumnListElementLength<Mixed>`, the four
//! `CollectionColumnAggregate<Mixed, Op>`, the `Subexpr` defaults, the
//! out-of-line `BPlusTree<Mixed|StringData>(Allocator&)` constructors and
//! `LnkLst(const Obj&, ColKey)` / `LnkLst::get`.
//!
//! The `Subexpr2<StringData|BinaryData|Mixed>` comparison builders
//! (`equal`, `like`, ...) are not here: no linked member calls them (the
//! parser builds its comparisons itself), so the link never asks for them.
//!
//! Queries only read. What the port must keep is behaviour (the values each
//! `evaluate` writes, the `description()` text) and the heap sequence (the
//! probe compares allocation logs), so every libstdc++ container the
//! expressions own or build (`std::vector`, `std::string`, the `ValueBase`
//! array) is mirrored block for block.
//!
//! Every expression object is created and destroyed by C++ code (query.o,
//! the parser) or by the `clone()`s here: the functions take `this` as a raw
//! pointer and use the offsets the layout probe measured. `this` is the
//! address of the `Subexpr` subobject, which is at offset 0 of each class.

use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::{operator_delete, operator_new};
pub(crate) use crate::query_engine::{rd, wr, CxxVec, LocalString, StringGuard, TableRef};
pub(crate) use crate::serializer::{s_append, s_bytes, s_move_construct, s_prepend};
pub(crate) use crate::unicode::{std_string_dispose, std_string_from_bytes};

pub(crate) mod columns;
pub(crate) mod dictionary;
pub(crate) mod link_map;
mod rtti;

pub(crate) use link_map::*;
pub(crate) use rtti::*;

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

// ValueBase: from-list flag, eight inline QueryValues, the value pointer,
// the size and the sorted flag.
pub(crate) const VB_FROM_LIST: usize = L::ValueBase_m_from_list;
pub(crate) const VB_CACHE: usize = L::ValueBase_m_cache;
pub(crate) const VB_FIRST: usize = L::ValueBase_m_first;
pub(crate) const VB_SIZE: usize = L::ValueBase_m_size;
pub(crate) const VB_SORTED: usize = L::ValueBase_m_sorted;
pub(crate) const VB_BYTES: usize = L::ValueBase_SIZE;
pub(crate) const VB_PREALLOC: usize = 8;
pub(crate) const QV_SIZE: usize = L::QueryValue_SIZE;
const _: () = assert!(VB_FROM_LIST == 0 && VB_CACHE == 8 && VB_FIRST == 200 && VB_SIZE == 208);
const _: () = assert!(VB_SORTED == 216 && VB_BYTES == 224 && QV_SIZE == 24 && L::Mixed_SIZE == 24);

// Value<int64_t>: the Subexpr vptr, ValueBase, then the comparison type in
// ValueBase's tail padding.
pub(crate) const VAL_BASE: usize = L::ValueInt_ValueBase;
pub(crate) const VAL_CMP: usize = L::ValueInt_m_comparison_type;
pub(crate) const VAL_SIZE: usize = L::ValueInt_SIZE;
const _: () = assert!(VAL_BASE == 8 && VAL_CMP == 225 && VAL_SIZE == 232);

// Subexpr::Index { row_index, sub_index, sub_size }
const _: () = assert!(L::SubexprIndex_SIZE == 24);
pub(crate) const IDX_ROW: usize = 0;
pub(crate) const IDX_SUB: usize = 8;
pub(crate) const IDX_SUB_SIZE: usize = 16;

// Virtual slots of Subexpr (byte offsets from the vptr).
pub(crate) const VS_CLONE: usize = L::Subexpr_clone_VSLOT;
pub(crate) const VS_SET_BASE_TABLE: usize = L::Subexpr_set_base_table_VSLOT;
pub(crate) const VS_DESCRIPTION: usize = L::Subexpr_description_VSLOT;
pub(crate) const VS_SET_CLUSTER: usize = L::Subexpr_set_cluster_VSLOT;
pub(crate) const VS_GET_BASE_TABLE: usize = L::Subexpr_get_base_table_VSLOT;
pub(crate) const VS_EVALUATE: usize = L::Subexpr_evaluate_VSLOT;
const _: () = assert!(VS_CLONE == 0x10 && VS_SET_BASE_TABLE == 0x18 && VS_DESCRIPTION == 0x20);
const _: () = assert!(VS_SET_CLUSTER == 0x28 && VS_GET_BASE_TABLE == 0x30 && VS_EVALUATE == 0x80);
const _: () = assert!(L::Subexpr_get_type_VSLOT == 0x78);
/// The deleting destructor's slot.
pub(crate) const VS_D0: usize = 0x08;

/// `Mixed::m_type` is the `DataType` plus one; zero is null.
pub(crate) const MT_NULL: u32 = 0;
pub(crate) const MT_INT: u32 = 1;
pub(crate) const MT_STRING: u32 = 3;
pub(crate) const MT_BINARY: u32 = 5;
pub(crate) const MT_LINK: u32 = 13;
pub(crate) const MT_TYPED_LINK: u32 = 17;

// DataType values returned by get_type().
const TYPE_INT: i32 = 0;
const TYPE_STRING: i32 = 2;
const TYPE_MIXED: i32 = 6;
const TYPE_LINK: i32 = 12;
const _: () = assert!(TYPE_INT == 0 && TYPE_STRING == 2 && TYPE_MIXED == 6 && TYPE_LINK == 12);

// ColKey bits
pub(crate) const COL_TYPE_SHIFT: u32 = 16;
pub(crate) const COL_TYPE_MASK: i64 = 0x3f;
pub(crate) const COL_TYPE_LINK: i64 = 12;
pub(crate) const COL_TYPE_BACKLINK: i64 = 14;
pub(crate) const ATTR_LIST: i64 = 1 << 27;
pub(crate) const ATTR_DICTIONARY: i64 = 1 << 28;
pub(crate) const ATTR_COLLECTION: i64 = 0x3800_0000;
pub(crate) const NULL_KEY: i64 = -1;
pub(crate) const NPOS: usize = usize::MAX;

#[inline]
pub(crate) fn col_type(col: i64) -> i64 {
    (col >> COL_TYPE_SHIFT) & COL_TYPE_MASK
}

/// `util::serializer::value_separator`
pub(crate) const VALUE_SEPARATOR: &[u8] = b".";

// ---------------------------------------------------------------------------
// Virtual calls on Subexpr objects
// ---------------------------------------------------------------------------

#[inline(always)]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vt: *const u8 = rd(obj, 0);
    rd(vt, slot)
}
/// `expr->clone()`: the `unique_ptr<Subexpr>` comes back in memory.
pub(crate) unsafe fn v_clone(expr: *const u8) -> *mut u8 {
    let f: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
        core::mem::transmute(vfn(expr, VS_CLONE));
    let mut out: *mut u8 = core::ptr::null_mut();
    f(&mut out, expr);
    out
}
/// `delete expr` (virtual deleting destructor).
pub(crate) unsafe fn v_delete(expr: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(expr, VS_D0));
    f(expr)
}
pub(crate) unsafe fn v_set_base_table(expr: *mut u8, t: TableRef) {
    let f: unsafe extern "C-unwind" fn(*mut u8, TableRef) = core::mem::transmute(vfn(expr, VS_SET_BASE_TABLE));
    f(expr, t)
}
pub(crate) unsafe fn v_set_cluster(expr: *mut u8, cluster: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) = core::mem::transmute(vfn(expr, VS_SET_CLUSTER));
    f(expr, cluster)
}
pub(crate) unsafe fn v_get_base_table(expr: *const u8) -> TableRef {
    let f: unsafe extern "C-unwind" fn(*const u8) -> TableRef = core::mem::transmute(vfn(expr, VS_GET_BASE_TABLE));
    f(expr)
}
pub(crate) unsafe fn v_description(ret: *mut u8, expr: *const u8, state: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, *mut u8) -> *mut u8 =
        core::mem::transmute(vfn(expr, VS_DESCRIPTION));
    f(ret, expr, state);
}
pub(crate) unsafe fn v_evaluate(expr: *mut u8, index: *mut u8, dest: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) = core::mem::transmute(vfn(expr, VS_EVALUATE));
    f(expr, index, dest)
}

/// Frees a raw `operator new` block unless disarmed (`new T(...)` whose
/// constructor throws).
pub(crate) struct NewGuard {
    pub(crate) p: *mut u8,
    pub(crate) size: usize,
}
impl Drop for NewGuard {
    fn drop(&mut self) {
        unsafe { operator_delete(self.p, self.size) }
    }
}
impl NewGuard {
    pub(crate) unsafe fn new(size: usize) -> Self {
        NewGuard { p: operator_new(size), size }
    }
    pub(crate) fn release(self) -> *mut u8 {
        let p = self.p;
        core::mem::forget(self);
        p
    }
}

// ---------------------------------------------------------------------------
// externs
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_Znam"]
    fn operator_new_array(n: usize) -> *mut u8;
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
    #[link_name = "__cxa_throw_bad_array_new_length"]
    fn throw_bad_array_new_length() -> !;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    pub(crate) fn const_table_ref_arrow(this: *const TableRef) -> *mut u8;
    #[link_name = "_ZN5realm4util10serializer18SerialisationState24describe_expression_typeB5cxx11ESt8optionalINS_24ExpressionComparisonTypeEE"]
    pub(crate) fn describe_expression_type(ret: *mut u8, state: *mut u8, cmp: u32) -> *mut u8;
    #[link_name = "_ZN5realm4util10serializer18SerialisationState16describe_columnsB5cxx11ERKNS_7LinkMapENS_6ColKeyE"]
    pub(crate) fn describe_columns(ret: *mut u8, state: *mut u8, link_map: *const u8, col: i64) -> *mut u8;
}

// ---------------------------------------------------------------------------
// std::string operator+
// ---------------------------------------------------------------------------

/// `std::move(lhs) + std::move(rhs)` (libstdc++ `operator+(string&&,
/// string&&)`): appends to `lhs` unless only `rhs` has the room, in which
/// case `lhs` is inserted at the front of `rhs`. The result is moved into
/// `ret`; both operands are left for their owners to destroy.
pub(crate) unsafe fn s_plus_rr(ret: *mut u8, lhs: *mut u8, rhs: *mut u8) {
    use crate::serializer::{s_cap, s_len};
    let size = s_len(lhs) + s_len(rhs);
    if size > s_cap(lhs) && size <= s_cap(rhs) {
        s_prepend(rhs, s_bytes(lhs));
        s_move_construct(ret, rhs);
    } else {
        s_append(lhs, s_bytes(rhs));
        s_move_construct(ret, lhs);
    }
}

// ---------------------------------------------------------------------------
// ValueBase
// ---------------------------------------------------------------------------

#[inline]
pub(crate) unsafe fn vb_first(vb: *const u8) -> *mut u8 {
    rd(vb, VB_FIRST)
}
#[inline]
pub(crate) unsafe fn vb_size(vb: *const u8) -> usize {
    rd(vb, VB_SIZE)
}
#[inline]
pub(crate) unsafe fn vb_from_list(vb: *const u8) -> bool {
    rd::<u8>(vb, VB_FROM_LIST) != 0
}
#[inline]
pub(crate) unsafe fn vb_at(vb: *const u8, i: usize) -> *mut u8 {
    vb_first(vb).add(i * QV_SIZE)
}

/// `ValueBase()`: eight null values, `m_first` on the cache, one value.
pub(crate) unsafe fn vb_default(vb: *mut u8) {
    for i in 0..VB_PREALLOC {
        wr::<u32>(vb, VB_CACHE + i * QV_SIZE, MT_NULL);
    }
    wr::<*mut u8>(vb, VB_FIRST, vb.add(VB_CACHE));
    wr::<usize>(vb, VB_SIZE, 1);
    wr::<u8>(vb, VB_SORTED, 0);
    wr::<u8>(vb, VB_FROM_LIST, 0);
}

/// `ValueBase::dealloc()` (also the destructor).
pub(crate) unsafe fn vb_dealloc(vb: *mut u8) {
    let first = vb_first(vb);
    if !first.is_null() {
        if vb_size(vb) > VB_PREALLOC {
            operator_delete_array(first);
        }
        wr::<*mut u8>(vb, VB_FIRST, core::ptr::null_mut());
    }
}

/// `void ValueBase::resize(size_t size)`
#[export_name = "_ZN5realm9ValueBase6resizeEm"]
pub unsafe extern "C-unwind" fn value_base_resize(vb: *mut u8, size: usize) {
    if size == vb_size(vb) {
        return;
    }
    vb_dealloc(vb);
    wr::<usize>(vb, VB_SIZE, size);
    if size > 0 {
        if size > VB_PREALLOC {
            if size > usize::MAX / 2 / QV_SIZE {
                throw_bad_array_new_length();
            }
            // `new QueryValue[size]`: no cookie, each value made null.
            let p = operator_new_array(size * QV_SIZE);
            for i in 0..size {
                wr::<u32>(p, i * QV_SIZE, MT_NULL);
            }
            wr::<*mut u8>(vb, VB_FIRST, p);
        } else {
            wr::<*mut u8>(vb, VB_FIRST, vb.add(VB_CACHE));
        }
    }
}

/// `ValueBase::init(from_link_list, nb_values)`
pub(crate) unsafe fn vb_init(vb: *mut u8, from_list: bool, n: usize) {
    wr::<u8>(vb, VB_FROM_LIST, from_list as u8);
    wr::<u8>(vb, VB_SORTED, 0);
    value_base_resize(vb, n);
}

/// `void ValueBase::init_for_links(bool only_unary_links, size_t size)`
#[export_name = "_ZN5realm9ValueBase14init_for_linksEbm"]
pub unsafe extern "C-unwind" fn value_base_init_for_links(vb: *mut u8, only_unary_links: u32, size: usize) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let only_unary_links: bool = only_unary_links as u8 != 0;
    if only_unary_links {
        vb_init(vb, false, 1);
        vb_set_null(vb, 0);
    } else {
        vb_init(vb, true, size);
    }
}

/// `set_null(ndx)`: `m_first[ndx] = QueryValue()` stores the type only.
#[inline]
pub(crate) unsafe fn vb_set_null(vb: *mut u8, i: usize) {
    wr::<u32>(vb_at(vb, i), 0, MT_NULL);
}
/// `set(ndx, int64_t)`
#[inline]
pub(crate) unsafe fn vb_set_int(vb: *mut u8, i: usize, v: i64) {
    let p = vb_at(vb, i);
    wr::<u32>(p, 0, MT_INT);
    wr::<i64>(p, 8, v);
}
/// `set(ndx, ObjKey)`: a `Link` value (the key, then a null table key).
#[inline]
pub(crate) unsafe fn vb_set_obj_key(vb: *mut u8, i: usize, key: i64) {
    let p = vb_at(vb, i);
    wr::<u32>(p, 0, if key == NULL_KEY { MT_NULL } else { MT_LINK });
    wr::<i64>(p, 8, key);
}
/// `set(ndx, Mixed)` / `set(ndx, QueryValue)`: the whole value.
#[inline]
pub(crate) unsafe fn vb_set_mixed(vb: *mut u8, i: usize, m: *const u8) {
    core::ptr::copy_nonoverlapping(m, vb_at(vb, i), QV_SIZE);
}

/// `ValueBase::operator=(const ValueBase&)`: init, then copy every value.
pub(crate) unsafe fn vb_assign(dst: *mut u8, src: *const u8) {
    vb_init(dst, vb_from_list(src), vb_size(src));
    let n = vb_size(src);
    let from = vb_first(src);
    for i in 0..n {
        vb_set_mixed(dst, i, from.add(i * QV_SIZE));
    }
}

// ---------------------------------------------------------------------------
// Value<int64_t> (a Rust-owned local)
// ---------------------------------------------------------------------------

/// A `Value<int64_t>` on the Rust stack (`list_refs` locals): vptr,
/// ValueBase and the comparison type, destroyed on drop.
#[repr(C, align(8))]
pub(crate) struct LocalValueInt(pub(crate) [u8; VAL_SIZE]);
const _: () = assert!(core::mem::size_of::<LocalValueInt>() == L::ValueInt_SIZE);
impl LocalValueInt {
    /// `Value<int64_t>()` in place: `this` must not move afterwards.
    pub(crate) unsafe fn init(&mut self) {
        let p = self.ptr();
        wr::<*const u8>(p, 0, value_int_vptr());
        vb_default(p.add(VAL_BASE));
        wr::<u16>(p, VAL_CMP, 0);
    }
    pub(crate) fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
    pub(crate) fn vb(&mut self) -> *mut u8 {
        unsafe { self.ptr().add(VAL_BASE) }
    }
}
impl Drop for LocalValueInt {
    fn drop(&mut self) {
        unsafe { vb_dealloc(self.vb()) }
    }
}
/// A zeroed (not yet constructed) local; call `init()` before use.
pub(crate) fn local_value_int() -> LocalValueInt {
    LocalValueInt([0; VAL_SIZE])
}

/// `QueryValue::get_int()` of value `i` (the payload as stored).
#[inline]
pub(crate) unsafe fn vb_get_int(vb: *const u8, i: usize) -> i64 {
    rd(vb_at(vb, i), 8)
}

// ---------------------------------------------------------------------------
// Subexpr defaults
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm7Subexpr14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn subexpr_set_base_table(_this: *mut u8, _t: TableRef) {}
#[export_name = "_ZN5realm7Subexpr11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn subexpr_set_cluster(_this: *mut u8, _c: *const u8) {}
#[export_name = "_ZNK5realm7Subexpr14get_base_tableEv"]
pub unsafe extern "C-unwind" fn subexpr_get_base_table(_this: *const u8) -> TableRef {
    TableRef { ptr: core::ptr::null_mut(), ver: 0 }
}
#[export_name = "_ZNK5realm7Subexpr16get_target_tableEv"]
pub unsafe extern "C-unwind" fn subexpr_get_target_table(_this: *const u8) -> TableRef {
    TableRef { ptr: core::ptr::null_mut(), ver: 0 }
}
#[export_name = "_ZNK5realm7Subexpr20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn subexpr_collect_dependencies(_this: *const u8, _tables: *mut u8) {}
#[export_name = "_ZNK5realm7Subexpr23has_constant_evaluationEv"]
pub unsafe extern "C-unwind" fn subexpr_has_constant_evaluation(_this: *const u8) -> bool {
    false
}
#[export_name = "_ZNK5realm7Subexpr16has_single_valueEv"]
pub unsafe extern "C-unwind" fn subexpr_has_single_value(_this: *const u8) -> bool {
    false
}
#[export_name = "_ZNK5realm7Subexpr19has_multiple_valuesEv"]
pub unsafe extern "C-unwind" fn subexpr_has_multiple_values(_this: *const u8) -> bool {
    false
}
#[export_name = "_ZNK5realm7Subexpr16has_search_indexEv"]
pub unsafe extern "C-unwind" fn subexpr_has_search_index(_this: *const u8) -> bool {
    false
}
#[export_name = "_ZNK5realm7Subexpr23has_indexes_in_link_mapEv"]
pub unsafe extern "C-unwind" fn subexpr_has_indexes_in_link_map(_this: *const u8) -> bool {
    false
}
/// `std::vector<ObjKey> Subexpr::find_all(Mixed) const`: empty. The 24-byte
/// `Mixed` argument travels in memory.
#[export_name = "_ZNK5realm7Subexpr8find_allENS_5MixedE"]
pub unsafe extern "C-unwind" fn subexpr_find_all(ret: *mut CxxVec<8>, _this: *const u8) -> *mut CxxVec<8> {
    ret.write(CxxVec::new());
    ret
}
/// `Mixed Subexpr::get_mixed() const`: null (the type only).
#[export_name = "_ZNK5realm7Subexpr9get_mixedEv"]
pub unsafe extern "C-unwind" fn subexpr_get_mixed(ret: *mut u8, _this: *const u8) -> *mut u8 {
    wr::<u32>(ret, 0, MT_NULL);
    ret
}
/// `util::Optional<ExpressionComparisonType> get_comparison_type() const`:
/// none (value byte and engaged byte both zero).
#[export_name = "_ZNK5realm7Subexpr19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn subexpr_get_comparison_type(_this: *const u8) -> u16 {
    0
}

#[export_name = "_ZNK5realm8Subexpr2IlE8get_typeEv"]
pub unsafe extern "C-unwind" fn subexpr2_int_get_type(_this: *const u8) -> i32 {
    TYPE_INT
}
#[export_name = "_ZNK5realm8Subexpr2INS_5MixedEE8get_typeEv"]
pub unsafe extern "C-unwind" fn subexpr2_mixed_get_type(_this: *const u8) -> i32 {
    TYPE_MIXED
}
#[export_name = "_ZNK5realm8Subexpr2INS_10StringDataEE8get_typeEv"]
pub unsafe extern "C-unwind" fn subexpr2_string_get_type(_this: *const u8) -> i32 {
    TYPE_STRING
}
#[export_name = "_ZNK5realm7ColumnsINS_4LinkEE8get_typeEv"]
pub unsafe extern "C-unwind" fn columns_link_get_type(_this: *const u8) -> i32 {
    TYPE_LINK
}

// ---------------------------------------------------------------------------
// Value<int64_t>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn val_vb(this: *const u8) -> *mut u8 {
    this.add(VAL_BASE) as *mut u8
}

/// `Value<int64_t>::~Value()`
#[export_name = "_ZN5realm5ValueIlED1Ev"]
pub unsafe extern "C-unwind" fn value_int_d1(this: *mut u8) {
    vb_dealloc(val_vb(this));
}
#[export_name = "_ZN5realm5ValueIlED0Ev"]
pub unsafe extern "C-unwind" fn value_int_d0(this: *mut u8) {
    vb_dealloc(val_vb(this));
    operator_delete(this, VAL_SIZE);
}

#[export_name = "_ZNK5realm5ValueIlE19has_multiple_valuesEv"]
pub unsafe extern "C-unwind" fn value_int_has_multiple_values(this: *const u8) -> bool {
    vb_from_list(val_vb(this))
}
#[export_name = "_ZNK5realm5ValueIlE16has_single_valueEv"]
pub unsafe extern "C-unwind" fn value_int_has_single_value(this: *const u8) -> bool {
    vb_size(val_vb(this)) == 1
}
#[export_name = "_ZNK5realm5ValueIlE23has_constant_evaluationEv"]
pub unsafe extern "C-unwind" fn value_int_has_constant_evaluation(_this: *const u8) -> bool {
    true
}
#[export_name = "_ZNK5realm5ValueIlE19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn value_int_get_comparison_type(this: *const u8) -> u16 {
    rd(this, VAL_CMP)
}
/// `Mixed Value<int64_t>::get_mixed() const`: the first value.
#[export_name = "_ZNK5realm5ValueIlE9get_mixedEv"]
pub unsafe extern "C-unwind" fn value_int_get_mixed(ret: *mut u8, this: *const u8) -> *mut u8 {
    core::ptr::copy_nonoverlapping(vb_first(val_vb(this)), ret, QV_SIZE);
    ret
}
/// `void Value<int64_t>::evaluate(Subexpr::Index&, ValueBase& destination)`:
/// `destination = *this`.
#[export_name = "_ZN5realm5ValueIlE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn value_int_evaluate(this: *mut u8, _index: *mut u8, dest: *mut u8) {
    vb_assign(dest, val_vb(this));
}
/// `std::unique_ptr<Subexpr> Value<int64_t>::clone() const`:
/// `new Value<int64_t>(*this)`.
#[export_name = "_ZNK5realm5ValueIlE5cloneEv"]
pub unsafe extern "C-unwind" fn value_int_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(VAL_SIZE);
    let p = g.p;
    // ValueBase(const ValueBase&): default members, then operator=.
    vb_default(p.add(VAL_BASE));
    vb_assign(p.add(VAL_BASE), val_vb(this));
    wr::<*const u8>(p, 0, value_int_vptr());
    wr::<u16>(p, VAL_CMP, rd(this, VAL_CMP));
    *ret = g.release();
    ret
}

/// `Value<int64_t>::value_to_string(ndx, state)`: "NULL", else the integer
/// through `print_value` (a stringstream).
unsafe fn value_int_value_to_string(ret: *mut u8, vb: *const u8, i: usize) {
    let v = vb_at(vb, i);
    if rd::<u32>(v, 0) == MT_NULL {
        std_string_from_bytes(ret, b"NULL");
    } else {
        print_value_int(ret, rd(v, 8));
    }
}

/// `util::serializer::print_value<int64_t>(v)`: `std::stringstream ss;
/// ss << v; return ss.str();`
pub(crate) unsafe fn print_value_int(ret: *mut u8, v: i64) {
    use crate::cxx::CxxObj;
    use crate::to_string::{
        destroy_stringstream, ostream_insert_long, release_stringstream_buf, stringstream_ctor, stringstream_str,
        STRINGSTREAM_WORDS,
    };
    let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
    stringstream_ctor(ss);
    guard.constructed(destroy_stringstream);
    ostream_insert_long(ss.add(L::StdStringstream_ostream).cast(), v);
    stringstream_str(ret, ss);
    release_stringstream_buf(ss);
    // ss is destroyed here (or during unwinding).
}

/// `std::string Value<int64_t>::description(SerialisationState&) const`
#[export_name = "_ZNK5realm5ValueIlE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn value_int_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let vb = val_vb(this);
    let sz = vb_size(vb);
    if vb_from_list(vb) {
        // describe_expression_type(m_comparison_type) + "{"
        let mut desc = LocalString::new();
        describe_expression_type(desc.ptr(), state, rd::<u16>(this, VAL_CMP) as u32);
        let dg = StringGuard(desc.ptr());
        s_append(desc.ptr(), b"{");
        for i in 0..sz {
            if i != 0 {
                s_append(desc.ptr(), b", ");
            }
            let mut v = LocalString::new();
            value_int_value_to_string(v.ptr(), vb, i);
            let vg = StringGuard(v.ptr());
            s_append(desc.ptr(), s_bytes(v.ptr()));
            drop(vg);
        }
        s_append(desc.ptr(), b"}");
        s_move_construct(ret, desc.ptr());
        drop(dg);
    } else if sz == 1 {
        value_int_value_to_string(ret, vb, 0);
    } else {
        std_string_from_bytes(ret, b"");
    }
    ret
}
