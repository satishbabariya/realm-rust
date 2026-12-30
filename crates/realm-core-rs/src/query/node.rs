//! The header-inline node templates of `query_engine.hpp` that query.o
//! instantiates: `ParentNode`'s inline members, `FloatDoubleNode<L, C>`,
//! `BinaryNode<C>`, `BoolNode<C>`, `TimestampNode<C>`, `DecimalNode<C>`,
//! `FixedBytesNode<C, T, A>`, `IntegerNode<L, C>` and `BetweenNode<L>`.
//!
//! Each function is generic over the leaf type ([`LeafT`]), the condition
//! ([`Cond`]) and the instantiation's vtable ([`Vt`]); the exported symbols
//! are generated (`exports.rs`).

use crate::table::Table;
use super::cond::{Cmp, Cond, Fixed};
use super::hset::{HKey, HSet, OptFixed, OptI64};
use super::leaf::*;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::cxx::{operator_delete, operator_new, CxxObj};
use crate::to_string::{
    destroy_stringstream, ostream_insert, stringstream_ctor, stringstream_str, Ostream, STRINGSTREAM_WORDS,
};
use crate::abi::array::ArrayPtr;
use crate::query_engine::*;
use crate::query_engine::strings::{util_format, Printable};
use crate::serializer::{
    print_value_bool, print_value_double, print_value_float, print_value_null, s_bytes, s_move_construct,
};
use crate::unicode::std_string_from_bytes;
use crate::array_integer::{
    find_first_in_range as int_null_find_first_in_range, int_find_first_in_range,
};
use crate::mixed::ostream_mixed;
use crate::table::objects::is_nullable as table_is_nullable;
pub(crate) use crate::serializer::describe_column;

/// A node class's vtable address point.
pub(crate) trait Vt {
    fn vt() -> *const u8;
}

extern "C-unwind" {
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn ostream_insert_long(out: *mut Ostream, v: i64) -> *mut Ostream;
}

/// `std::stringstream ss; ss << value; return ss.str();` (the generic
/// `serializer::print_value<T>`).
///
/// # Safety
/// `ret` is storage for a `std::string`; `insert` writes only through the stream it is given.
pub(crate) unsafe fn stream_to_string(ret: *mut u8, insert: impl FnOnce(*mut Ostream)) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
        let ss = guard.ptr();
        stringstream_ctor(ss);
        guard.constructed(destroy_stringstream);
        insert(ss.add(L::StdStringstream_ostream).cast());
        stringstream_str(ret, ss);
        guard.destroy();
        ret
    }
}
#[export_name = "_ZN5realm4util10serializer11print_valueIlEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
/// # Safety
/// `ret` is storage for a `std::string`.
pub unsafe extern "C-unwind" fn print_value_long(ret: *mut u8, v: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        stream_to_string(ret, |os| {
            ostream_insert_long(os, v);
        })
    }
}
/// `ss << d` is `ss << d.to_string()`.
#[export_name = "_ZN5realm4util10serializer11print_valueINS_10Decimal128EEENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEET_"]
///
/// # Safety
/// `ret` is storage for a `std::string`.
pub unsafe extern "C-unwind" fn print_value_decimal(ret: *mut u8, v: Decimal128) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        stream_to_string(ret, |os| {
            let mut t = Str::new();
            crate::decimal128::to_string(t.ptr(), &v);
            let g = StringGuard(t.ptr());
            ostream_insert(os, crate::serializer::s_ptr(t.ptr()), crate::serializer::s_len(t.ptr()) as isize);
            drop(g);
        })
    }
}
/// `print_value(Mixed)` (generic: `ss << m`).
///
/// # Safety
/// `ret` is storage for a `std::string`; `m` points to a live `Mixed` whose string or binary payload, if any, is readable.
pub(crate) unsafe fn print_value_mixed(ret: *mut u8, m: *const Mixed) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        stream_to_string(ret, |os| {
            ostream_mixed(os, m);
        })
    }
}

#[inline]
pub(crate) fn obj_new(size: usize) -> *mut u8 {
    // SAFETY: `operator new` has no preconditions (it throws on failure).
    unsafe { operator_new(size) }
}

// ---------------------------------------------------------------------------
// std::string building
// ---------------------------------------------------------------------------

/// A `std::string` temporary in Rust memory. Never moved: SSO points into
/// itself.
pub(crate) type Str = LocalString;

/// `col + " " + cond + " " + value` with GCC's evaluation order: the three
/// operands are produced right to left by the caller-supplied closures, then
/// concatenated left to right through `operator+(string&&, const char*)` and
/// `operator+(string&&, string&&)`.
///
/// # Safety
/// `ret` is storage for a `std::string`; each closure builds a `std::string` in the storage it is given.
pub(crate) unsafe fn describe3(
    ret: *mut u8,
    value: impl FnOnce(*mut u8),
    cond: impl FnOnce(*mut u8),
    col: impl FnOnce(*mut u8),
) -> *mut u8 {
    // SAFETY: the caller guarantees `ret` and the closures (see `# Safety`).
    unsafe {
        let mut v = Str::new();
        value(v.ptr());
        let gv = StringGuard(v.ptr());
        let mut c = Str::new();
        cond(c.ptr());
        let gc = StringGuard(c.ptr());
        let mut k = Str::new();
        col(k.ptr());
        let gk = StringGuard(k.ptr());
        // (k + " ") → t1 (moved out of k)
        crate::serializer::s_append(k.ptr(), b" ");
        let mut t1 = Str::new();
        s_move_construct(t1.ptr(), k.ptr());
        let g1 = StringGuard(t1.ptr());
        let mut t2 = Str::new();
        crate::query_expression::s_plus_rr(t2.ptr(), t1.ptr(), c.ptr());
        let g2 = StringGuard(t2.ptr());
        crate::serializer::s_append(t2.ptr(), b" ");
        let mut t3 = Str::new();
        s_move_construct(t3.ptr(), t2.ptr());
        let g3 = StringGuard(t3.ptr());
        crate::query_expression::s_plus_rr(ret, t3.ptr(), v.ptr());
        drop(g3);
        drop(g2);
        drop(g1);
        drop(gk);
        drop(gc);
        drop(gv);
        ret
    }
}

/// `state.describe_column(m_table, m_condition_column_key)`
///
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `ParentNode` with its table set; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn describe_col(ret: *mut u8, this: *const u8, state: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe_column(ret, state, table_ref(this), cond_col(this));
    }
}

// ---------------------------------------------------------------------------
// ParentNode: header-inline members emitted out of line
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm10ParentNodeD2Ev"]
/// # Safety
/// `this` points to a live `ParentNode`, not used again.
pub unsafe extern "C-unwind" fn parent_node_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_destroy(this)
    }
}
#[export_name = "_ZN5realm10ParentNode4initEb"]
/// # Safety
/// `this` points to a live `ParentNode` with its table set.
pub unsafe extern "C-unwind" fn parent_node_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        parent_init(this, will_query_ranges)
    }
}
#[export_name = "_ZN5realm10ParentNode9set_tableENS_13ConstTableRefE"]
/// # Safety
/// `this` points to a live `ParentNode` (and its children); `table` refers to a live `Table`.
pub unsafe extern "C-unwind" fn parent_node_set_table(this: *mut u8, table: TableRef) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_table(this, table)
    }
}
#[export_name = "_ZN5realm10ParentNode11set_clusterEPKNS_7ClusterE"]
/// # Safety
/// `this` points to a live `ParentNode` (and its children) with its table set; `cluster` to a live `Cluster` of that table.
pub unsafe extern "C-unwind" fn parent_node_set_cluster(this: *mut u8, cluster: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_cluster(this, cluster)
    }
}
/// `void add_child(std::unique_ptr<ParentNode> child)` (the argument is a
/// temporary the caller owns and destroys).
#[export_name = "_ZN5realm10ParentNode9add_childESt10unique_ptrIS0_St14default_deleteIS0_EE"]
///
/// # Safety
/// `this` points to a live `ParentNode`; `child` to a live `std::unique_ptr<ParentNode>`, moved from.
pub unsafe extern "C-unwind" fn parent_node_add_child(this: *mut u8, child: *mut *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut cur = this;
        loop {
            let c: *mut u8 = (*pn(cur)).child;
            if c.is_null() {
                break;
            }
            cur = c;
        }
        // m_child = std::move(child): the old m_child is null here.
        (*pn(cur)).child = *child;
        *child = core::ptr::null_mut();
    }
}
#[export_name = "_ZN5realm10ParentNode15gather_childrenERSt6vectorIPS0_SaIS2_EE"]
/// # Safety
/// `this` points to a live `ParentNode`; `v` to a valid `std::vector<ParentNode*>`.
pub unsafe extern "C-unwind" fn parent_node_gather_children(this: *mut u8, v: *mut CxxVec<8>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        gather_children(this, &mut *v)
    }
}
#[export_name = "_ZNK5realm10ParentNode8describeB5cxx11ERNS_4util10serializer18SerialisationStateE"]
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `ParentNode`; `state` to a live `util::serializer::SerialisationState`.
pub unsafe extern "C-unwind" fn parent_node_describe(ret: *mut u8, _this: *const u8, _state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"");
        ret
    }
}
#[export_name = "_ZNK5realm10ParentNode18describe_conditionB5cxx11Ev"]
/// # Safety
/// `ret` is storage for a `std::string`.
pub unsafe extern "C-unwind" fn parent_node_describe_condition(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"matches");
        ret
    }
}
/// `s = describe(state); if (m_child) s = s + " and " + m_child->describe_expression(state);`
#[export_name = "_ZNK5realm10ParentNode19describe_expressionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
///
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `ParentNode`; `state` to a live `util::serializer::SerialisationState`.
pub unsafe extern "C-unwind" fn parent_node_describe_expression(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // std::string s; s = describe(state);
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, *mut u8) -> *mut u8 =
            core::mem::transmute(vfn(this, VS_DESCRIBE));
        f(ret, this, state);
        let child: *const u8 = (*pn(this)).child;
        if !child.is_null() {
            let gret = StringGuard(ret);
            let mut c = Str::new();
            v_describe_expression(c.ptr(), child, state);
            let gc = StringGuard(c.ptr());
            // s + " and ": __str_concat (reserve both lengths, append both).
            let mut t = Str::new();
            crate::db::s_concat(t.ptr(), s_bytes(ret), b" and ");
            let gt = StringGuard(t.ptr());
            let mut r = Str::new();
            crate::query_expression::s_plus_rr(r.ptr(), t.ptr(), c.ptr());
            let gr = StringGuard(r.ptr());
            crate::serializer::s_move_assign(ret, r.ptr());
            drop(gr);
            drop(gt);
            drop(gc);
            core::mem::forget(gret);
        }
        ret
    }
}
/// `return m_child ? m_child->validate() : "";`
#[export_name = "_ZN5realm10ParentNode8validateB5cxx11Ev"]
///
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `ParentNode`.
pub unsafe extern "C-unwind" fn parent_node_validate(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let child: *mut u8 = (*pn(this)).child;
        if child.is_null() {
            std_string_from_bytes(ret, b"");
        } else {
            v_validate(ret, child);
        }
        ret
    }
}
/// # Safety
/// `ret` is storage for a `std::string`; `node` points to a live `ParentNode`.
pub(crate) unsafe fn v_validate(ret: *mut u8, node: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8) -> *mut u8 =
            core::mem::transmute(vfn(node, L::ParentNode_validate_VSLOT));
        f(ret, node);
    }
}
#[export_name = "_ZNK5realm10ParentNode16has_search_indexEv"]
pub extern "C" fn parent_node_has_search_index(_this: *const u8) -> bool {
    false
}
#[export_name = "_ZN5realm10ParentNode16index_based_keysEv"]
pub extern "C" fn parent_node_index_based_keys(_this: *mut u8) -> *const u8 {
    core::ptr::null()
}
#[export_name = "_ZNK5realm10ParentNode20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub extern "C" fn parent_node_collect_dependencies(_this: *const u8, _v: *mut u8) {}
#[export_name = "_ZN5realm10ParentNode13table_changedEv"]
pub extern "C" fn parent_node_table_changed(_this: *mut u8) {}
#[export_name = "_ZN5realm10ParentNode15cluster_changedEv"]
pub extern "C" fn parent_node_cluster_changed(_this: *mut u8) {}
#[export_name = "_ZN5realm10ParentNode20do_consume_conditionERS0_"]
pub extern "C" fn parent_node_do_consume_condition(_this: *mut u8, _other: *mut u8) -> bool {
    false
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

/// `m_leaf.emplace(m_table->get_alloc()); m_cluster->init_leaf(col, &*m_leaf);`
///
/// # Safety
/// `this` points to a live node with its table and cluster set; `leaf` is its optional leaf.
pub(crate) unsafe fn leaf_changed<T: LeafT>(this: *mut u8, leaf: OptLeaf<T>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let alloc = table_alloc(table_ptr(this));
        leaf.emplace(alloc);
        crate::cluster::Cluster::from_ptr(cluster_of(this)).init_leaf(cond_col(this), leaf.ptr().add(T::PAYLOAD));
    }
}

/// `std::unique_ptr<ParentNode>(new X(*this))`
///
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`; `copy` constructs a `size`-byte node in the storage it is given.
pub(crate) unsafe fn clone_with(ret: *mut *mut u8, size: usize, copy: impl FnOnce(*mut u8)) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let p = obj_new(size);
        let g = HeapGuard(p, size);
        copy(p);
        core::mem::forget(g);
        *ret = p;
        ret
    }
}

/// `TConditionFunction::description()` as a `std::string`.
///
/// # Safety
/// `ret` is storage for a `std::string`.
pub(crate) unsafe fn desc<C: Cond>(ret: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, C::DESC);
        ret
    }
}

/// `m_value_is_null`-style table lookups.
///
/// # Safety
/// `this` points to a live `ParentNode` with its table set.
pub(crate) unsafe fn has_general_index(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        table_search_index_type(Table::from_ptr(const_arrow(this)), cond_col(this)) == INDEX_TYPE_GENERAL
    }
}
#[inline]
/// # Safety
/// `this` points to a live `ParentNode` with its table set.
pub(crate) unsafe fn const_arrow(this: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::query_expression::const_table_ref_arrow((&raw mut (*pn(this)).table).cast())
    }
}
/// `index_evaluator.init(m_table->get_search_index(col), value)`
///
/// # Safety
/// `this` points to a live `ParentNode` with its table set; `ie` to a live `IndexEvaluator`; `value`'s string payload, if any, is readable.
pub(crate) unsafe fn ie_init(this: *mut u8, ie: *mut u8, value: Mixed) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let index = table_get_search_index(Table::from_ptr(const_arrow(this)), cond_col(this));
        index_evaluator_init(ie, index, value);
    }
}
#[inline]
pub(crate) fn mixed(t: i32, w: [u64; 2]) -> Mixed {
    Mixed { m_type: (t + 1) as u32, _pad: 0, w }
}
#[inline]
pub(crate) fn mixed_null() -> Mixed {
    Mixed { m_type: 0, _pad: 0, w: [0; 2] }
}

// ---------------------------------------------------------------------------
// FloatDoubleNode<BasicArray<float|double>, C>
// ---------------------------------------------------------------------------

pub(crate) trait FloatLeaf: LeafT {
    type F: Copy + Cmp;
    fn of(v: Self::V) -> Self::F;
    fn is_null(v: Self::F) -> bool;
    /// `print_value(v)` into `ret`.
    ///
    /// # Safety
    /// `ret` is storage for a `std::string`.
    unsafe fn print(ret: *mut u8, v: Self::F);
}
impl FloatLeaf for LFloat {
    type F = f32;
    fn of(v: f32) -> f32 {
        v
    }
    /// `null::is_null_float`: the exact quiet-NaN pattern 0x7fc000aa.
    fn is_null(v: f32) -> bool {
        v.to_bits() == 0x7fc0_00aa
    }
    unsafe fn print(ret: *mut u8, v: f32) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            print_value_float(ret, v);
        }
    }
}
impl FloatLeaf for LDouble {
    type F = f64;
    fn of(v: f64) -> f64 {
        v
    }
    fn is_null(v: f64) -> bool {
        v.to_bits() == 0x7ff8_0000_0000_00aa
    }
    unsafe fn print(ret: *mut u8, v: f64) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            print_value_double(ret, v);
        }
    }
}
const FD_VALUE: usize = L::FloatNode_m_value;
const FD_LEAF: usize = L::FloatNode_m_leaf;
pub(crate) const FD_SIZE: usize = L::FloatNode_SIZE;
const _: () = assert!(FD_VALUE == L::DoubleNode_m_value && FD_LEAF == L::DoubleNode_m_leaf && FD_SIZE == L::DoubleNode_SIZE);

#[inline]
/// # Safety
/// `this` points to a live `FloatDoubleNode` of this instantiation.
unsafe fn fd_leaf<T: FloatLeaf>(this: *mut u8) -> OptLeaf<T> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(FD_LEAF))
    }
}
/// # Safety
/// `this` points to a live `FloatDoubleNode` of this instantiation, not used again.
unsafe fn fd_destroy<T: FloatLeaf, V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        fd_leaf::<T>(this).reset();
        parent_destroy(this);
    }
}
/// # Safety
/// `this` points to a live `FloatDoubleNode` of this instantiation, not used again.
pub(crate) unsafe fn fd_d1<T: FloatLeaf, V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        fd_destroy::<T, V>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `FloatDoubleNode` of this instantiation, not used again.
pub(crate) unsafe fn fd_d0<T: FloatLeaf, V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        fd_destroy::<T, V>(this);
        operator_delete(this, FD_SIZE);
    }
}
/// # Safety
/// `this` points to a live `FloatDoubleNode` of this instantiation with its table and cluster set.
pub(crate) unsafe fn fd_cluster_changed<T: FloatLeaf>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, fd_leaf::<T>(this))
    }
}
/// # Safety
/// `this` points to a live `FloatDoubleNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn fd_find_first_local<T: FloatLeaf, C: Cond>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let value: T::F = rd(this, FD_VALUE);
        let nullable = table_is_nullable(const_arrow(this), cond_col(this));
        let leaf = fd_leaf::<T>(this);
        let value_nan = nullable && T::is_null(value);
        for s in start..end {
            let v = T::of(leaf.get(s));
            let vn = nullable && T::is_null(v);
            if C::t(&v, &value, vn, value_nan) {
                return s;
            }
        }
        NPOS
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `FloatDoubleNode` of this instantiation; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn fd_describe<T: FloatLeaf>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| T::print(v, rd(this, FD_VALUE)),
            |c| v_describe_condition(c, this),
            |k| describe_col(k, this, state),
        )
    }
}
/// # Safety
/// `ret` is storage for a `std::string`.
pub(crate) unsafe fn fd_describe_condition<C: Cond>(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        desc::<C>(ret)
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `FloatDoubleNode` of this instantiation.
pub(crate) unsafe fn fd_clone<T: FloatLeaf, V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, FD_SIZE, |p| {
            parent_node_c1(p, this);
            wr::<T::F>(p, FD_VALUE, rd(this, FD_VALUE));
            wr(p, 0, V::vt());
            fd_leaf::<T>(p).init();
        })
    }
}
/// # Safety
/// `ret` is storage for a `std::string`; `node` points to a live `ParentNode`.
pub(crate) unsafe fn v_describe_condition(ret: *mut u8, node: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
            core::mem::transmute(vfn(node, VS_DESCRIBE_CONDITION));
        f(ret, node);
    }
}

/// `FloatDoubleNode(T v, ColKey)` / `(null, ColKey)`: `m_dT = 1.0`.
///
/// # Safety
/// `this` is storage for a `FloatDoubleNode` of this instantiation.
pub(crate) unsafe fn fd_construct<T: FloatLeaf, V: Vt>(this: *mut u8, v: T::F, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr(this, FD_VALUE, v);
        fd_leaf::<T>(this).init();
        (*pn(this)).condition_column_key = col;
        (*pn(this)).dt = 1.0f64;
        wr(this, 0, V::vt());
    }
}

// ---------------------------------------------------------------------------
// OwnedBinaryData
// ---------------------------------------------------------------------------

extern "C-unwind" {
    #[link_name = "_Znam"]
    fn operator_new_array(n: usize) -> *mut u8;
}
extern "C" {
    #[link_name = "_ZdaPv"]
    fn operator_delete_array(p: *mut u8);
}

/// `OwnedData(const char* data, size_t size)` at `p`.
///
/// # Safety
/// `p`/`this` is storage for an `OwnedData`; `data` is null or `size` readable bytes.
pub(crate) unsafe fn owned_data_construct(p: *mut u8, data: *const u8, size: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr::<*mut u8>(p, 0, core::ptr::null_mut());
        wr::<usize>(p, 8, size);
        if !data.is_null() {
            let buf = operator_new_array(size);
            wr(p, 0, buf);
            core::ptr::copy_nonoverlapping(data, buf, size);
        }
    }
}
#[export_name = "_ZN5realm9OwnedDataC2EPKcm"]
/// # Safety
/// `p`/`this` is storage for an `OwnedData`; `data` is null or `size` readable bytes.
pub unsafe extern "C-unwind" fn owned_data_c2(this: *mut u8, data: *const u8, size: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        owned_data_construct(this, data, size)
    }
}
#[export_name = "_ZN5realm9OwnedDataC1EPKcm"]
/// # Safety
/// `p`/`this` is storage for an `OwnedData`; `data` is null or `size` readable bytes.
pub unsafe extern "C-unwind" fn owned_data_c1(this: *mut u8, data: *const u8, size: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        owned_data_construct(this, data, size)
    }
}
/// # Safety
/// `p` points to a live `OwnedData`, not used again.
pub(crate) unsafe fn owned_data_destroy(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let buf: *mut u8 = rd(p, 0);
        if !buf.is_null() {
            operator_delete_array(buf);
        }
    }
}
/// `OwnedBinaryData::get()`
///
/// # Safety
/// `p` points to a live `OwnedData`.
pub(crate) unsafe fn owned_data_get(p: *const u8) -> StringData {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        StringData { data: rd(p, 0), size: rd(p, 8) }
    }
}

// ---------------------------------------------------------------------------
// BinaryNode<C>
// ---------------------------------------------------------------------------

const BN_VALUE: usize = L::BinNode_m_value;
const BN_LEAF: usize = L::BinNode_m_leaf;
pub(crate) const BN_SIZE: usize = L::BinNode_SIZE;

#[inline]
/// # Safety
/// `this` points to a live `BinaryNode` of this instantiation.
unsafe fn bn_leaf(this: *mut u8) -> OptLeaf<LBinary> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(BN_LEAF))
    }
}
/// # Safety
/// `this` points to a live `BinaryNode` of this instantiation, not used again.
unsafe fn bn_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        bn_leaf(this).reset();
        owned_data_destroy(this.add(BN_VALUE));
        parent_destroy(this);
    }
}
/// # Safety
/// `this` points to a live `BinaryNode` of this instantiation, not used again.
pub(crate) unsafe fn bn_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bn_destroy::<V>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `BinaryNode` of this instantiation, not used again.
pub(crate) unsafe fn bn_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bn_destroy::<V>(this);
        operator_delete(this, BN_SIZE);
    }
}
/// # Safety
/// `this` points to a live `BinaryNode` of this instantiation with its table and cluster set.
pub(crate) unsafe fn bn_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, bn_leaf(this))
    }
}
/// # Safety
/// `this` points to a live `BinaryNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn bn_find_first_local<C: Cond>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let leaf = bn_leaf(this);
        for s in start..end {
            let value = leaf.get(s);
            if C::bin(owned_data_get(this.add(BN_VALUE)), value) {
                return s;
            }
        }
        NPOS
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `BinaryNode` of this instantiation; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn bn_describe<C: Cond>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| {
                let b = owned_data_get(this.add(BN_VALUE));
                crate::serializer::print_value_binary(v, b.data, b.size);
            },
            |c| {
                desc::<C>(c);
            },
            |k| describe_col(k, this, state),
        )
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `BinaryNode` of this instantiation.
pub(crate) unsafe fn bn_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, BN_SIZE, |p| {
            parent_node_c1(p, this);
            let g = CtorGuard { this: p, dtor: parent_destroy };
            let v = owned_data_get(this.add(BN_VALUE));
            owned_data_construct(p.add(BN_VALUE), v.data, v.size);
            g.disarm();
            wr(p, 0, V::vt());
            bn_leaf(p).init();
        })
    }
}
/// `BinaryNode(BinaryData v, ColKey)`: `m_dT = 100.0`.
///
/// # Safety
/// `this` is storage for a `BinaryNode` of this instantiation.
pub(crate) unsafe fn bn_construct<V: Vt>(this: *mut u8, v: StringData, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        let g = CtorGuard { this, dtor: parent_destroy };
        owned_data_construct(this.add(BN_VALUE), v.data, v.size);
        g.disarm();
        bn_leaf(this).init();
        wr(this, 0, V::vt());
        (*pn(this)).condition_column_key = col;
        (*pn(this)).dt = 100.0f64;
    }
}

// ---------------------------------------------------------------------------
// BoolNode<C>
// ---------------------------------------------------------------------------

const BO_VALUE: usize = L::BoolNodeEq_m_value;
const BO_LEAF: usize = L::BoolNodeEq_m_leaf;
const BO_IE: usize = L::BoolNodeEq_m_index_evaluator;
pub(crate) const BO_SIZE: usize = L::BoolNodeEq_SIZE;

/// `std::optional<bool>` (value, engaged).
#[inline]
///
/// # Safety
/// `p` points to a live `std::optional<bool>`.
unsafe fn opt_bool(p: *const u8) -> Option<bool> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if *p.add(1) != 0 {
            Some(*p != 0)
        } else {
            None
        }
    }
}
#[inline]
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation.
unsafe fn bo_leaf(this: *mut u8) -> OptLeaf<LBoolNull> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(BO_LEAF))
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation, not used again.
unsafe fn bo_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        opt_ie_destroy(this.add(BO_IE));
        bo_leaf(this).reset();
        parent_destroy(this);
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation, not used again.
pub(crate) unsafe fn bo_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bo_destroy::<V>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `BoolNode` of this instantiation, not used again.
pub(crate) unsafe fn bo_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bo_destroy::<V>(this);
        operator_delete(this, BO_SIZE);
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation with its table and cluster set.
pub(crate) unsafe fn bo_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, bo_leaf(this))
    }
}
/// `Mixed(std::optional<bool>)`
fn mixed_opt_bool(v: Option<bool>) -> Mixed {
    match v {
        Some(b) => mixed(L::DataType_Bool, [b as u64, 0]),
        None => mixed_null(),
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation with its table set.
pub(crate) unsafe fn bo_init<const EQ: bool>(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_init(this, will_query_ranges);
        if EQ && opt_ie_engaged(this.add(BO_IE)) {
            ie_init(this, this.add(BO_IE), mixed_opt_bool(opt_bool(this.add(BO_VALUE))));
            (*pn(this)).dt = 0.0f64;
        }
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation with its table set.
pub(crate) unsafe fn bo_table_changed<const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if EQ {
            if has_general_index(this) {
                opt_ie_assign_default(this.add(BO_IE));
            } else {
                opt_ie_reset(this.add(BO_IE));
            }
        }
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation.
pub(crate) unsafe fn bo_index_based_keys(this: *mut u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        opt_ie_ptr(this.add(BO_IE))
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation.
pub(crate) unsafe fn bo_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        opt_ie_engaged(this.add(BO_IE))
    }
}
/// # Safety
/// `this` points to a live `BoolNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn bo_find_first_local<C: Cond, const EQ: bool>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if EQ && opt_ie_engaged(this.add(BO_IE)) {
            return index_evaluator_do_search_index(this.add(BO_IE), cluster_of(this), start, end);
        }
        let value = opt_bool(this.add(BO_VALUE));
        let value_is_null = value.is_none();
        let leaf = bo_leaf(this);
        for s in start..end {
            let v = leaf.get(s);
            // std::optional<bool> compares as its value when both are engaged.
            if C::t(&v.unwrap_or(false), &value.unwrap_or(false), v.is_none(), value_is_null) {
                return s;
            }
        }
        NPOS
    }
}
/// `print_value(std::optional<bool>)`: `"NULL"` or the bool.
///
/// # Safety
/// `ret` is storage for a `std::string`.
unsafe fn print_opt_bool(ret: *mut u8, v: Option<bool>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        match v {
            Some(b) => {
                print_value_bool(ret, b as i32);
            }
            None => {
                std_string_from_bytes(ret, b"NULL");
            }
        }
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `BoolNode` of this instantiation; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn bo_describe<C: Cond>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| print_opt_bool(v, opt_bool(this.add(BO_VALUE))),
            |c| {
                desc::<C>(c);
            },
            |k| describe_col(k, this, state),
        )
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `BoolNode` of this instantiation.
pub(crate) unsafe fn bo_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, BO_SIZE, |p| {
            parent_node_c1(p, this);
            wr::<u16>(p, BO_VALUE, rd(this, BO_VALUE));
            bo_leaf(p).init();
            let g = CtorGuard { this: p, dtor: parent_destroy };
            opt_ie_copy_construct(p.add(BO_IE), this.add(BO_IE));
            g.disarm();
            wr(p, 0, V::vt());
        })
    }
}
/// `BoolNode(util::Optional<bool> v, ColKey)`
///
/// # Safety
/// `this` is storage for a `BoolNode` of this instantiation.
pub(crate) unsafe fn bo_construct<V: Vt>(this: *mut u8, v: Option<bool>, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr::<[u8; 2]>(this, BO_VALUE, [v.unwrap_or(false) as u8, v.is_some() as u8]);
        bo_leaf(this).init();
        wr::<u8>(this, BO_IE + IE_SIZE, 0);
        wr(this, 0, V::vt());
        (*pn(this)).condition_column_key = col;
    }
}

// ---------------------------------------------------------------------------
// TimestampNodeBase / TimestampNode<C>
// ---------------------------------------------------------------------------

const TS_VALUE: usize = L::TimestampNodeBase_m_value;
const TS_LEAF: usize = L::TimestampNodeBase_m_leaf;
const TS_BASE_SIZE: usize = L::TimestampNodeBase_SIZE;
const TS_IE: usize = L::TsNodeEq_m_index_evaluator;
pub(crate) const TS_SIZE: usize = L::TsNodeEq_SIZE;

#[inline]
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation.
unsafe fn ts_leaf(this: *mut u8) -> OptLeaf<LTimestamp> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(TS_LEAF))
    }
}
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation, not used again.
unsafe fn ts_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        opt_ie_destroy(this.add(TS_IE));
        ts_leaf(this).reset();
        parent_destroy(this);
    }
}
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation, not used again.
pub(crate) unsafe fn ts_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ts_destroy::<V>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `TimestampNode` of this instantiation, not used again.
pub(crate) unsafe fn ts_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ts_destroy::<V>(this);
        operator_delete(this, TS_SIZE);
    }
}
#[export_name = "_ZN5realm17TimestampNodeBase15cluster_changedEv"]
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation with its table and cluster set.
pub unsafe extern "C-unwind" fn ts_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, ts_leaf(this))
    }
}
fn mixed_timestamp(t: Timestamp) -> Mixed {
    if t.is_null {
        return mixed_null();
    }
    let mut w = [0u64; 2];
    const _: () = assert!(core::mem::size_of::<Timestamp>() <= 16);
    // SAFETY: `w` has room for a `Timestamp`; the write is unaligned.
    unsafe { core::ptr::write_unaligned(w.as_mut_ptr().cast::<Timestamp>(), t) };
    mixed(L::DataType_Timestamp, w)
}
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation with its table set.
pub(crate) unsafe fn ts_init<const EQ: bool>(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_init(this, will_query_ranges);
        if EQ && opt_ie_engaged(this.add(TS_IE)) {
            ie_init(this, this.add(TS_IE), mixed_timestamp(rd(this, TS_VALUE)));
            (*pn(this)).dt = 0.0f64;
        }
    }
}
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation with its table set.
pub(crate) unsafe fn ts_table_changed<const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if EQ {
            if has_general_index(this) {
                opt_ie_assign_default(this.add(TS_IE));
            } else {
                opt_ie_reset(this.add(TS_IE));
            }
        }
    }
}
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation.
pub(crate) unsafe fn ts_index_based_keys(this: *mut u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        opt_ie_ptr(this.add(TS_IE))
    }
}
/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation.
pub(crate) unsafe fn ts_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        opt_ie_engaged(this.add(TS_IE))
    }
}

/// `ArrayTimestamp::find_first<C>(value, begin, end)`
pub(crate) trait TsFind {
    /// The first match in `begin..end`.
    ///
    /// # Safety
    /// `leaf` points to an initialized `ArrayTimestamp`; `begin..end` is within it.
    unsafe fn find(leaf: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize;
}
macro_rules! ts_find {
    ($c:ty, $f:ident) => {
        impl TsFind for $c {
            unsafe fn find(leaf: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
                // SAFETY: the trait method's contract (see its `# Safety`).
                unsafe {
                    crate::array_timestamp::$f(leaf, value, begin, end)
                }
            }
        }
    };
}
ts_find!(super::cond::Equal, find_first_equal);
ts_find!(super::cond::NotEqual, find_first_not_equal);
ts_find!(super::cond::Greater, find_first_greater);
ts_find!(super::cond::Less, find_first_less);
ts_find!(super::cond::GreaterEqual, find_first_greater_equal);
ts_find!(super::cond::LessEqual, find_first_less_equal);

/// # Safety
/// `this` points to a live `TimestampNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn ts_find_first_local<C: TsFind, const EQ: bool>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if EQ && opt_ie_engaged(this.add(TS_IE)) {
            return index_evaluator_do_search_index(this.add(TS_IE), cluster_of(this), start, end);
        }
        C::find(ts_leaf(this).ptr(), rd(this, TS_VALUE), start, end)
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `TimestampNode` of this instantiation; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn ts_describe<C: Cond>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| {
                let w: [u64; 2] = rd(this, TS_VALUE);
                crate::serializer::print_value_timestamp(v, w[0], w[1]);
            },
            |c| {
                desc::<C>(c);
            },
            |k| describe_col(k, this, state),
        )
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `TimestampNode` of this instantiation.
pub(crate) unsafe fn ts_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, TS_SIZE, |p| {
            parent_node_c1(p, this);
            wr::<Timestamp>(p, TS_VALUE, rd(this, TS_VALUE));
            ts_leaf(p).init();
            let g = CtorGuard { this: p, dtor: parent_destroy };
            opt_ie_copy_construct(p.add(TS_IE), this.add(TS_IE));
            g.disarm();
            wr(p, 0, V::vt());
        })
    }
}
/// `TimestampNodeBase(Timestamp v, ColKey)`: `m_dT = 2.0`.
///
/// # Safety
/// `this` is storage for a `TimestampNode` of this instantiation.
pub(crate) unsafe fn ts_construct<V: Vt>(this: *mut u8, v: Timestamp, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr(this, TS_VALUE, v);
        ts_leaf(this).init();
        (*pn(this)).condition_column_key = col;
        (*pn(this)).dt = 2.0f64;
        wr::<u8>(this, TS_IE + IE_SIZE, 0);
        wr(this, 0, V::vt());
    }
}
const _: () = assert!(TS_IE == TS_BASE_SIZE);

// ---------------------------------------------------------------------------
// DecimalNodeBase / DecimalNode<C>
// ---------------------------------------------------------------------------

const DN_VALUE: usize = L::DecimalNodeBase_m_value;
const DN_LEAF: usize = L::DecimalNodeBase_m_leaf;
pub(crate) const DN_SIZE: usize = L::DecNodeEq_SIZE;

#[inline]
/// # Safety
/// `this` points to a live `DecimalNode` of this instantiation.
unsafe fn dn_leaf(this: *mut u8) -> OptLeaf<LDecimal> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(DN_LEAF))
    }
}
/// # Safety
/// `this` points to a live `DecimalNode` of this instantiation, not used again.
unsafe fn dn_destroy<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        dn_leaf(this).reset();
        parent_destroy(this);
    }
}
/// # Safety
/// `this` points to a live `DecimalNode` of this instantiation, not used again.
pub(crate) unsafe fn dn_d1<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dn_destroy::<V>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `DecimalNode` of this instantiation, not used again.
pub(crate) unsafe fn dn_d0<V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        dn_destroy::<V>(this);
        operator_delete(this, DN_SIZE);
    }
}
#[export_name = "_ZN5realm15DecimalNodeBase15cluster_changedEv"]
/// # Safety
/// `this` points to a live `DecimalNode` of this instantiation with its table and cluster set.
pub unsafe extern "C-unwind" fn dn_cluster_changed(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, dn_leaf(this))
    }
}
#[export_name = "_ZN5realm15DecimalNodeBase4initEb"]
/// # Safety
/// `this` points to a live `DecimalNode` of this instantiation with its table set.
pub unsafe extern "C-unwind" fn dn_init(this: *mut u8, will_query_ranges: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let will_query_ranges: bool = will_query_ranges as u8 != 0;
        parent_init(this, will_query_ranges);
        (*pn(this)).dd = 100.0f64;
    }
}
/// # Safety
/// `this` points to a live `DecimalNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn dn_find_first_local<C: Cond>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let value: Decimal128 = rd(this, DN_VALUE);
        let value_is_null = value.is_null();
        let leaf = dn_leaf(this);
        for i in start..end {
            let v = leaf.get(i);
            if C::t(&v, &value, v.is_null(), value_is_null) {
                return i;
            }
        }
        NPOS
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `DecimalNode` of this instantiation; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn dn_describe<C: Cond>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| {
                let d: Decimal128 = rd(this, DN_VALUE);
                print_value_decimal(v, d);
            },
            |c| {
                desc::<C>(c);
            },
            |k| describe_col(k, this, state),
        )
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `DecimalNode` of this instantiation.
pub(crate) unsafe fn dn_clone<V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, DN_SIZE, |p| {
            parent_node_c1(p, this);
            wr::<Decimal128>(p, DN_VALUE, rd(this, DN_VALUE));
            dn_leaf(p).init();
            wr(p, 0, V::vt());
        })
    }
}
/// # Safety
/// `this` is storage for a `DecimalNode` of this instantiation.
pub(crate) unsafe fn dn_construct<V: Vt>(this: *mut u8, v: Decimal128, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr(this, DN_VALUE, v);
        dn_leaf(this).init();
        (*pn(this)).condition_column_key = col;
        wr(this, 0, V::vt());
    }
}

// ---------------------------------------------------------------------------
// FixedBytesNodeBase<T, A> / FixedBytesNode<C, T, A>
// ---------------------------------------------------------------------------

pub(crate) trait FixedLeaf<const N: usize>: LeafT<V = Option<Fixed<N>>> {
    const BASE_SIZE: usize;
    const EQ_SIZE: usize;
    const OPT_VALUE: usize;
    const IE: usize;
    const NEEDLES: usize;
    const NB_NEEDLES: usize;
    const MIXED_TYPE: i32;
    /// `print_value(v)` into `ret`.
    ///
    /// # Safety
    /// `ret` is storage for a `std::string`.
    unsafe fn print(ret: *mut u8, v: &Fixed<N>);
    /// `m_leaf->find_first(v, start, end)`
    ///
    /// # Safety
    /// `leaf` points to an initialized leaf of this type; `v` to a live
    /// optional; `start..end` is within the leaf.
    unsafe fn find_first(leaf: *const u8, v: *const OptFixed<N>, start: usize, end: usize) -> usize;
}
impl FixedLeaf<12> for LObjectId {
    const BASE_SIZE: usize = L::OidBase_SIZE;
    const EQ_SIZE: usize = L::OidNodeEq_SIZE;
    const OPT_VALUE: usize = L::OidNodeEq_m_optional_value;
    const IE: usize = L::OidNodeEq_m_index_evaluator;
    const NEEDLES: usize = L::OidNodeEq_m_needles;
    const NB_NEEDLES: usize = L::OidNodeEq_m_nb_needles;
    const MIXED_TYPE: i32 = L::DataType_ObjectId;
    unsafe fn print(ret: *mut u8, v: &Fixed<12>) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            let mut w = [0u64; 2];
            core::ptr::copy_nonoverlapping(v.0.as_ptr(), w.as_mut_ptr().cast::<u8>(), 12);
            crate::serializer::print_value_object_id(ret, w[0], w[1]);
        }
    }
    unsafe fn find_first(leaf: *const u8, v: *const OptFixed<12>, start: usize, end: usize) -> usize {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            crate::array_fixed_bytes::object_id::null_find_first(leaf, v.cast(), start, end)
        }
    }
}
impl FixedLeaf<16> for LUuid {
    const BASE_SIZE: usize = L::UuidBase_SIZE;
    const EQ_SIZE: usize = L::UuidNodeEq_SIZE;
    const OPT_VALUE: usize = L::UuidNodeEq_m_optional_value;
    const IE: usize = L::UuidNodeEq_m_index_evaluator;
    const NEEDLES: usize = L::UuidNodeEq_m_needles;
    const NB_NEEDLES: usize = L::UuidNodeEq_m_nb_needles;
    const MIXED_TYPE: i32 = L::DataType_UUID;
    unsafe fn print(ret: *mut u8, v: &Fixed<16>) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            let w: [u64; 2] = core::mem::transmute(v.0);
            crate::serializer::print_value_uuid(ret, w[0], w[1]);
        }
    }
    unsafe fn find_first(leaf: *const u8, v: *const OptFixed<16>, start: usize, end: usize) -> usize {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            crate::array_fixed_bytes::uuid::null_find_first(leaf, v.cast(), start, end)
        }
    }
}
const FB_VALUE: usize = L::OidBase_m_value;
const FB_LEAF: usize = L::OidBase_m_leaf;
const FB_VALUE_IS_NULL: usize = L::OidBase_m_value_is_null;
const _: () = assert!(FB_VALUE == L::UuidBase_m_value && FB_LEAF == L::UuidBase_m_leaf);
const _: () = assert!(FB_VALUE_IS_NULL == L::UuidBase_m_value_is_null);
const _: () = assert!(L::OidBase_SIZE == L::OidNodeNe_SIZE);

#[inline]
/// # Safety
/// `this` points to a live `FixedBytesNode` of this instantiation.
unsafe fn fb_leaf<T: FixedLeaf<N>, const N: usize>(this: *mut u8) -> OptLeaf<T> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(FB_LEAF))
    }
}
#[inline]
/// # Safety
/// `this` points to a live `FixedBytesNode` of this instantiation.
unsafe fn fb_value<const N: usize>(this: *const u8) -> Fixed<N> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(this, FB_VALUE)
    }
}
#[inline]
/// # Safety
/// `this` points to a live `FixedBytesNode` of this instantiation.
unsafe fn fb_value_is_null(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd::<u8>(this, FB_VALUE_IS_NULL) != 0
    }
}
#[inline]
/// # Safety
/// `this` points to a live `FixedBytesNode` of this instantiation.
unsafe fn fb_needles<T: FixedLeaf<N>, const N: usize>(this: *mut u8) -> HSet<OptFixed<N>> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        HSet::at(this.add(T::NEEDLES))
    }
}
/// # Safety
/// `this` (`p`) points to a live `FixedBytesNode` of this instantiation, not used again.
unsafe fn fb_destroy<T: FixedLeaf<N>, V: Vt, const N: usize, const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        if EQ {
            fb_needles::<T, N>(this).destroy();
            opt_ie_destroy(this.add(T::IE));
        }
        fb_leaf::<T, N>(this).reset();
        parent_destroy(this);
    }
}
/// # Safety
/// `this` (`p`) points to a live `FixedBytesNode` of this instantiation, not used again.
pub(crate) unsafe fn fb_d1<T: FixedLeaf<N>, V: Vt, const N: usize, const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        fb_destroy::<T, V, N, EQ>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `FixedBytesNode` of this instantiation, not used again.
pub(crate) unsafe fn fb_d0<T: FixedLeaf<N>, V: Vt, const N: usize, const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        fb_destroy::<T, V, N, EQ>(this);
        operator_delete(this, if EQ { T::EQ_SIZE } else { T::BASE_SIZE });
    }
}
/// # Safety
/// `this` points to a live `FixedBytesNode` of this instantiation with its table and cluster set.
pub(crate) unsafe fn fb_cluster_changed<T: FixedLeaf<N>, const N: usize>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, fb_leaf::<T, N>(this))
    }
}
/// # Safety
/// `this` points to a live `FixedBytesNode` of this instantiation with its table set.
pub(crate) unsafe fn fb_base_init(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_init(this, will_query_ranges);
        (*pn(this)).dd = 100.0f64;
    }
}
/// # Safety
/// `this` points to a live `FixedBytesNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn fb_find_first_local<T: FixedLeaf<N>, C: Cond, const N: usize>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let value = fb_value::<N>(this);
        let vnull = fb_value_is_null(this);
        let leaf = fb_leaf::<T, N>(this);
        for i in start..end {
            let r = match leaf.get(i) {
                Some(v) => C::t(&v, &value, false, vnull),
                None => C::t(&Fixed([0; N]), &value, true, vnull),
            };
            if r {
                return i;
            }
        }
        NPOS
    }
}
/// `m_value_is_null ? print_value(null()) : print_value(m_value)`
///
/// # Safety
/// `p`/`ret` is storage for the result; `this` points to a live `FixedBytesNode` of this instantiation.
unsafe fn fb_print_value<T: FixedLeaf<N>, const N: usize>(ret: *mut u8, this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if fb_value_is_null(this) {
            print_value_null(ret);
        } else {
            T::print(ret, &fb_value::<N>(this));
        }
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `FixedBytesNode` of this instantiation; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn fb_describe<T: FixedLeaf<N>, C: Cond, const N: usize>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| fb_print_value::<T, N>(v, this),
            |c| {
                desc::<C>(c);
            },
            |k| describe_col(k, this, state),
        )
    }
}
/// # Safety
/// `p`/`ret` is storage for the result; `this` points to a live `FixedBytesNode` of this instantiation.
unsafe fn fb_base_copy<T: FixedLeaf<N>, const N: usize>(p: *mut u8, this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_node_c1(p, this);
        wr::<Fixed<N>>(p, FB_VALUE, fb_value::<N>(this));
        fb_leaf::<T, N>(p).init();
        wr::<u8>(p, FB_VALUE_IS_NULL, rd(this, FB_VALUE_IS_NULL));
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `FixedBytesNode` of this instantiation.
pub(crate) unsafe fn fb_clone<T: FixedLeaf<N>, V: Vt, const N: usize, const EQ: bool>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, if EQ { T::EQ_SIZE } else { T::BASE_SIZE }, |p| {
            fb_base_copy::<T, N>(p, this);
            if EQ {
                // FixedBytesNode<Equal>'s implicit copy constructor.
                wr::<OptFixed<N>>(p, T::OPT_VALUE, rd(this, T::OPT_VALUE));
                let g = CtorGuard { this: p, dtor: |p| fb_leaf_parent_destroy::<T, N>(p) };
                opt_ie_copy_construct(p.add(T::IE), this.add(T::IE));
                let g2 = CtorGuard { this: p, dtor: |p| opt_ie_destroy(p.add(T::IE)) };
                fb_needles::<T, N>(p).copy_construct(fb_needles::<T, N>(this.cast_mut()));
                g2.disarm();
                g.disarm();
                wr::<usize>(p, T::NB_NEEDLES, rd(this, T::NB_NEEDLES));
            }
            wr(p, 0, V::vt());
        })
    }
}
/// # Safety
/// `this` (`p`) points to a live `FixedBytesNode` of this instantiation, not used again.
unsafe fn fb_leaf_parent_destroy<T: FixedLeaf<N>, const N: usize>(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        fb_leaf::<T, N>(p).reset();
        parent_destroy(p);
    }
}
/// `FixedBytesNodeBase(T v, ColKey)` / `(null, ColKey)` and the `Equal`
/// members' default initializers.
///
/// # Safety
/// `this` is storage for a `FixedBytesNode` of this instantiation.
pub(crate) unsafe fn fb_construct<T: FixedLeaf<N>, V: Vt, const N: usize, const EQ: bool>(this: *mut u8, v: Option<Fixed<N>>, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        wr(this, FB_VALUE, v.unwrap_or(Fixed([0; N])));
        fb_leaf::<T, N>(this).init();
        wr::<u8>(this, FB_VALUE_IS_NULL, v.is_none() as u8);
        (*pn(this)).condition_column_key = col;
        if EQ {
            wr::<OptFixed<N>>(this, T::OPT_VALUE, OptFixed::none());
            wr::<u8>(this, T::IE + IE_SIZE, 0);
            fb_needles::<T, N>(this).construct();
            wr::<usize>(this, T::NB_NEEDLES, 0);
        }
        wr(this, 0, V::vt());
    }
}
/// `FixedBytesNode<Equal>(ColKey, const Mixed* begin, const Mixed* end)`
///
/// # Safety
/// `this` is storage for a `FixedBytesNode` of this instantiation; `begin..end` is a range of live `Mixed`s.
pub(crate) unsafe fn fb_construct_list<T: FixedLeaf<N>, V: Vt, const N: usize>(this: *mut u8, col: i64, begin: *const Mixed, end: *const Mixed) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        fb_construct::<T, V, N, true>(this, None, col);
        let g = CtorGuard { this, dtor: |p| fb_destroy::<T, V, N, true>(p) };
        let set = fb_needles::<T, N>(this);
        let mut it = begin;
        while it != end {
            let m = &*it;
            if m.m_type == 0 {
                set.insert(OptFixed::none());
            } else if m.m_type == (T::MIXED_TYPE + 1) as u32 {
                set.insert(OptFixed::some(core::ptr::read_unaligned(m.w.as_ptr().cast::<Fixed<N>>())));
            }
            it = it.add(1);
        }
        if set.len() == 0 {
            crate::tokenizer::throw_invalid_argument(b"No arguments to compare to");
        }
        g.disarm();
    }
}
/// # Safety
/// `this` points to a live `FixedBytesNode<Equal>` of this leaf type with its table set.
pub(crate) unsafe fn fb_eq_init<T: FixedLeaf<N>, const N: usize>(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        fb_base_init(this, will_query_ranges);
        let nb = fb_needles::<T, N>(this).len();
        wr::<usize>(this, T::NB_NEEDLES, nb);
        if !fb_value_is_null(this) {
            wr::<OptFixed<N>>(this, T::OPT_VALUE, OptFixed::some(fb_value::<N>(this)));
        }
        if nb == 0 && fb_eq_has_search_index(this) {
            // m_index_evaluator = std::make_optional(IndexEvaluator{});
            opt_ie_assign_default(this.add(T::IE));
            let ov: OptFixed<N> = rd(this, T::OPT_VALUE);
            let m = if ov.engaged {
                let mut w = [0u64; 2];
                core::ptr::write_unaligned(w.as_mut_ptr().cast::<Fixed<N>>(), ov.value);
                mixed(T::MIXED_TYPE, w)
            } else {
                mixed_null()
            };
            ie_init(this, this.add(T::IE), m);
            (*pn(this)).dt = 0.0f64;
        }
    }
}
/// # Safety
/// `this` points to a live `FixedBytesNode<Equal>` of this leaf type.
pub(crate) unsafe fn fb_eq_index_based_keys<T: FixedLeaf<N>, const N: usize>(this: *mut u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        opt_ie_ptr(this.add(T::IE))
    }
}
/// # Safety
/// `this` points to a live `FixedBytesNode<Equal>` of this leaf type.
pub(crate) unsafe fn fb_eq_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        has_general_index(this)
    }
}
/// # Safety
/// `this` points to a live `FixedBytesNode<Equal>` of this leaf type, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn fb_eq_find_first_local<T: FixedLeaf<N>, const N: usize>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if start >= end {
            return NPOS;
        }
        if rd::<usize>(this, T::NB_NEEDLES) != 0 {
            let set = fb_needles::<T, N>(this);
            let leaf = fb_leaf::<T, N>(this);
            let linear = set.len() < 22;
            for i in start..end {
                let e = match leaf.get(i) {
                    Some(v) => OptFixed::some(v),
                    None => OptFixed::none(),
                };
                let hit = if linear {
                    let mut found = false;
                    set.for_each(|k| found |= !found && k.eq(&e));
                    found
                } else {
                    set.contains(&e)
                };
                if hit {
                    return i;
                }
            }
            return NPOS;
        }
        if opt_ie_engaged(this.add(T::IE)) {
            return index_evaluator_do_search_index(this.add(T::IE), cluster_of(this), start, end);
        }
        let ov: OptFixed<N> = rd(this, T::OPT_VALUE);
        let leaf = fb_leaf::<T, N>(this);
        if end - start == 1 {
            let v = leaf.get(start);
            let same = match v {
                Some(x) => ov.engaged && x == ov.value,
                None => !ov.engaged,
            };
            return if same { start } else { NPOS };
        }
        T::find_first(leaf.ptr(), &ov, start, end)
    }
}
/// # Safety
/// `this` and `other` point to live `FixedBytesNode<Equal>` of this leaf types.
pub(crate) unsafe fn fb_eq_do_consume_condition<T: FixedLeaf<N>, const N: usize>(this: *mut u8, other: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let set = fb_needles::<T, N>(this);
        let opt = |p: *const u8| if fb_value_is_null(p) { OptFixed::none() } else { OptFixed::some(fb_value::<N>(p)) };
        if set.len() == 0 {
            set.insert(opt(this));
        }
        let oset = fb_needles::<T, N>(other);
        if oset.len() == 0 {
            set.insert(opt(other));
        } else {
            oset.for_each(|v| set.insert(v));
        }
        true
    }
}
/// `print_value(std::optional<T>)`
///
/// # Safety
/// `ret` is storage for a `std::string`.
unsafe fn print_opt_fixed<T: FixedLeaf<N>, const N: usize>(ret: *mut u8, v: OptFixed<N>) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if v.engaged {
            T::print(ret, &v.value);
        } else {
            std_string_from_bytes(ret, b"NULL");
        }
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `FixedBytesNode<Equal>` of this leaf type; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn fb_eq_describe<T: FixedLeaf<N>, const N: usize>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut col = Str::new();
        describe_col(col.ptr(), this, state);
        let gcol = StringGuard(col.ptr());
        let set = fb_needles::<T, N>(this.cast_mut());
        if set.len() == 0 {
            // util::format("%1 %2 %3", col_descr, Equal::description(), value)
            let mut v = Str::new();
            fb_print_value::<T, N>(v.ptr(), this);
            let gv = StringGuard(v.ptr());
            let mut d = Str::new();
            desc::<super::cond::Equal>(d.ptr());
            let gd = StringGuard(d.ptr());
            let args = [Printable::std_string(col.ptr()), Printable::std_string(d.ptr()), Printable::std_string(v.ptr())];
            util_format(ret, c"%1 %2 %3", &args);
            drop(gd);
            drop(gv);
        } else {
            let mut list = Str::new();
            crate::serializer::s_init_empty(list.ptr());
            let gl = StringGuard(list.ptr());
            let mut is_first = true;
            set.for_each(|k| {
                in_list_item(list.ptr(), is_first, |s| print_opt_fixed::<T, N>(s, k));
                is_first = false;
            });
            let args = [Printable::std_string(col.ptr()), Printable::std_string(list.ptr())];
            util_format(ret, c"%1 IN {%2}", &args);
            drop(gl);
        }
        drop(gcol);
        ret
    }
}

/// `list_contents += util::format("%1%2", is_first ? "" : ", ", print_value(it));`
///
/// # Safety
/// `list` points to a live `std::string`; `print` builds a `std::string` in the storage it is given.
pub(crate) unsafe fn in_list_item(list: *mut u8, is_first: bool, print: impl FnOnce(*mut u8)) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut pv = Str::new();
        print(pv.ptr());
        let pg = StringGuard(pv.ptr());
        let sep: &[u8] = if is_first { b"" } else { b", " };
        let args = [Printable::bytes(sep), Printable::std_string(pv.ptr())];
        let mut f = Str::new();
        util_format(f.ptr(), c"%1%2", &args);
        let fg = StringGuard(f.ptr());
        crate::serializer::s_append(list, s_bytes(f.ptr()));
        drop(fg);
        drop(pg);
    }
}

// ---------------------------------------------------------------------------
// IntegerNodeBase<L> / IntegerNode<L, C> (L = ArrayInteger | ArrayIntNull)
// ---------------------------------------------------------------------------

/// `int64_t(d)` as GCC compiles it (`cvttsd2si`, INT64_MIN when out of range).
#[inline]
fn cvtt_i64(d: f64) -> i64 {
    use core::arch::x86_64::{_mm_cvttsd_si64, _mm_set_sd};
    // SAFETY: SSE2 is part of the x86-64 baseline.
    unsafe { _mm_cvttsd_si64(_mm_set_sd(d)) }
}

pub(crate) trait IntLeaf: LeafT {
    /// `TConditionValue`
    type CV: HKey;
    const VALUE: usize;
    const LEAF: usize;
    const BASE_SIZE: usize;
    const EQ_SIZE: usize;
    const NEEDLES: usize;
    const NB_NEEDLES: usize;
    const IE: usize;
    fn cv_int(v: i64) -> Self::CV;
    fn cv_null() -> Option<Self::CV>;
    /// Element `i` as a condition value.
    ///
    /// # Safety
    /// `leaf` points to an initialized leaf of this type; `i` is less than its size.
    unsafe fn key(leaf: *const u8, i: usize) -> Self::CV;
    /// `Mixed(v)`
    ///
    /// # Safety
    /// None beyond the impl's: both build the `Mixed` from plain values.
    unsafe fn mixed(v: Self::CV) -> Mixed;
    /// `print_value(v)` into `ret`.
    ///
    /// # Safety
    /// `ret` is storage for a `std::string`.
    unsafe fn print(ret: *mut u8, v: Self::CV);
    /// `m_leaf->find_first<C>(value, start, end)`
    ///
    /// # Safety
    /// `leaf` points to an initialized leaf of this type; `start..end` is within it.
    unsafe fn find_first<C: Cond>(leaf: *const u8, v: Self::CV, start: usize, end: usize) -> usize;
    /// `m_leaf->find<C>(value, start, end, state)`
    ///
    /// # Safety
    /// `leaf` points to an initialized leaf of this type; `start..end` is
    /// within it; `st` points to a live `QueryStateBase`.
    unsafe fn find<C: Cond>(leaf: *const u8, v: Self::CV, start: usize, end: usize, st: *mut u8);
}
impl IntLeaf for LInt {
    type CV = i64;
    const VALUE: usize = L::IntNodeBaseInt_m_value;
    const LEAF: usize = L::IntNodeBaseInt_m_leaf;
    const BASE_SIZE: usize = L::IntNodeBaseInt_SIZE;
    const EQ_SIZE: usize = L::IntNodeEqInt_SIZE;
    const NEEDLES: usize = L::IntNodeEqInt_m_needles;
    const NB_NEEDLES: usize = L::IntNodeEqInt_m_nb_needles;
    const IE: usize = L::IntNodeEqInt_m_index_evaluator;
    fn cv_int(v: i64) -> i64 {
        v
    }
    fn cv_null() -> Option<i64> {
        None
    }
    unsafe fn key(leaf: *const u8, i: usize) -> i64 {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            LInt::get(leaf, i)
        }
    }
    unsafe fn mixed(v: i64) -> Mixed {
        mixed(L::DataType_Int, [v as u64, 0])
    }
    unsafe fn print(ret: *mut u8, v: i64) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            print_value_long(ret, v);
        }
    }
    unsafe fn find_first<C: Cond>(leaf: *const u8, v: i64, start: usize, end: usize) -> usize {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            let a = ArrayPtr(leaf.cast_mut());
            let end = if end == NPOS { a.size() } else { end };
            for i in start..end {
                if C::t(&a.get(i), &v, false, false) {
                    return i;
                }
            }
            NPOS
        }
    }
    unsafe fn find<C: Cond>(leaf: *const u8, v: i64, start: usize, end: usize, st: *mut u8) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            let a = ArrayPtr(leaf.cast_mut());
            let end = if end == NPOS { a.size() } else { end };
            for i in start..end {
                if C::t(&a.get(i), &v, false, false) && !state_match(st, i) {
                    return;
                }
            }
        }
    }
}
/// `ArrayIntNull::find_impl<C>`: element 0 is the null value; with `Equal`
/// the C++ falls back to a raw `Array` scan, which matches the same slots.
///
/// # Safety
/// `leaf` points to an initialized `ArrayIntNull`; `start..end` is within it.
unsafe fn int_null_find_impl<C: Cond>(leaf: *const u8, v: OptI64, start: usize, end: usize, mut hit: impl FnMut(usize) -> bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let a = ArrayPtr(leaf.cast_mut());
        let null_value = a.get(0);
        let find_null = !v.engaged;
        let end2 = (if end == NPOS { a.size() - 1 } else { end }) + 1;
        let value = if find_null { null_value } else { v.v };
        for i in start + 1..end2 {
            let x = a.get(i);
            if C::t(&x, &value, x == null_value, find_null) && !hit(i - 1) {
                return;
            }
        }
    }
}
impl IntLeaf for LIntNull {
    type CV = OptI64;
    const VALUE: usize = L::IntNodeBaseNull_m_value;
    const LEAF: usize = L::IntNodeBaseNull_m_leaf;
    const BASE_SIZE: usize = L::IntNodeBaseNull_SIZE;
    const EQ_SIZE: usize = L::IntNodeEqNull_SIZE;
    const NEEDLES: usize = L::IntNodeEqNull_m_needles;
    const NB_NEEDLES: usize = L::IntNodeEqNull_m_nb_needles;
    const IE: usize = L::IntNodeEqNull_m_index_evaluator;
    fn cv_int(v: i64) -> OptI64 {
        OptI64::some(v)
    }
    fn cv_null() -> Option<OptI64> {
        Some(OptI64::NONE)
    }
    unsafe fn key(leaf: *const u8, i: usize) -> OptI64 {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            match LIntNull::get(leaf, i) {
                Some(v) => OptI64::some(v),
                None => OptI64::NONE,
            }
        }
    }
    unsafe fn mixed(v: OptI64) -> Mixed {
        if v.engaged {
            mixed(L::DataType_Int, [v.v as u64, 0])
        } else {
            mixed_null()
        }
    }
    /// `print_value(std::optional<int64_t>)`
    unsafe fn print(ret: *mut u8, v: OptI64) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            if v.engaged {
                print_value_long(ret, v.v);
            } else {
                std_string_from_bytes(ret, b"NULL");
            }
        }
    }
    unsafe fn find_first<C: Cond>(leaf: *const u8, v: OptI64, start: usize, end: usize) -> usize {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            if end.wrapping_sub(start) == 1 {
                // c(opt_int, value, !opt_int, !value)
                let x = LIntNull::get(leaf, start);
                let r = C::t(&x.unwrap_or(0), &v.v, x.is_none(), !v.engaged);
                return if r { start } else { NPOS };
            }
            let mut found = NPOS;
            int_null_find_impl::<C>(leaf, v, start, end, |i| {
                found = i;
                false
            });
            found
        }
    }
    unsafe fn find<C: Cond>(leaf: *const u8, v: OptI64, start: usize, end: usize, st: *mut u8) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            int_null_find_impl::<C>(leaf, v, start, end, |i| state_match(st, i));
        }
    }
}

#[inline]
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation.
unsafe fn in_leaf<T: IntLeaf>(this: *mut u8) -> OptLeaf<T> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(T::LEAF))
    }
}
#[inline]
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation.
unsafe fn in_value<T: IntLeaf>(this: *const u8) -> T::CV {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        rd(this, T::VALUE)
    }
}
#[inline]
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation.
unsafe fn in_needles<T: IntLeaf>(this: *mut u8) -> HSet<T::CV> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        HSet::at(this.add(T::NEEDLES))
    }
}
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation, not used again.
unsafe fn in_destroy<T: IntLeaf, V: Vt, const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        if EQ {
            opt_ie_destroy(this.add(T::IE));
            in_needles::<T>(this).destroy();
        }
        in_leaf::<T>(this).reset();
        parent_destroy(this);
    }
}
/// `~IntegerNodeBase()` (D2 only: the class is abstract).
///
/// # Safety
/// `this` points to a live `IntegerNodeBase` of this leaf type, not used again.
pub(crate) unsafe fn in_base_d2<T: IntLeaf, V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        in_destroy::<T, V, false>(this)
    }
}
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation, not used again.
pub(crate) unsafe fn in_d1<T: IntLeaf, V: Vt, const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        in_destroy::<T, V, EQ>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `IntegerNode` of this instantiation, not used again.
pub(crate) unsafe fn in_d0<T: IntLeaf, V: Vt, const EQ: bool>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        in_destroy::<T, V, EQ>(this);
        operator_delete(this, if EQ { T::EQ_SIZE } else { T::BASE_SIZE });
    }
}
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation with its table and cluster set.
pub(crate) unsafe fn in_cluster_changed<T: IntLeaf>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, in_leaf::<T>(this))
    }
}
/// # Safety
/// `this` points to a live `IntegerNodeBase` of this leaf type with its table set.
pub(crate) unsafe fn in_base_init(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_init(this, will_query_ranges);
        (*pn(this)).dt = 0.25f64;
    }
}
/// `IntegerNodeBase::describe`: `col + " " + describe_condition() + " " + print_value(m_value)`.
///
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `IntegerNodeBase` of this leaf type; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn in_base_describe<T: IntLeaf>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        describe3(
            ret,
            |v| T::print(v, in_value::<T>(this)),
            |c| v_describe_condition(c, this),
            |k| describe_col(k, this, state),
        )
    }
}
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn in_find_first_local<T: IntLeaf, C: Cond>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        T::find_first::<C>(in_leaf::<T>(this).ptr(), in_value::<T>(this), start, end)
    }
}
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn in_find_all_local<T: IntLeaf, C: Cond>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        T::find::<C>(in_leaf::<T>(this).ptr(), in_value::<T>(this), start, end, (*pn(this)).state);
        end
    }
}
/// # Safety
/// `ret` is storage for a `std::string`.
pub(crate) unsafe fn in_describe_condition<C: Cond>(ret: *mut u8, _this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        desc::<C>(ret)
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `IntegerNode` of this instantiation.
pub(crate) unsafe fn in_clone<T: IntLeaf, V: Vt, const EQ: bool>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, if EQ { T::EQ_SIZE } else { T::BASE_SIZE }, |p| {
            parent_node_c1(p, this);
            wr::<T::CV>(p, T::VALUE, in_value::<T>(this));
            in_leaf::<T>(p).init();
            if EQ {
                // IntegerNode(const IntegerNode&): m_needles(from.m_needles), the
                // rest default-initialised.
                let g = CtorGuard { this: p, dtor: |p| in_destroy_base_members::<T>(p) };
                in_needles::<T>(p).copy_construct(in_needles::<T>(this.cast_mut()));
                g.disarm();
                wr::<usize>(p, T::NB_NEEDLES, 0);
                wr::<u8>(p, T::IE + IE_SIZE, 0);
            }
            wr(p, 0, V::vt());
        })
    }
}
/// # Safety
/// `this` points to a live `IntegerNode` of this instantiation, not used again.
unsafe fn in_destroy_base_members<T: IntLeaf>(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        in_leaf::<T>(p).reset();
        parent_destroy(p);
    }
}
/// `IntegerNode(TConditionValue value, ColKey)`
///
/// # Safety
/// `this` is storage for a `IntegerNode` of this instantiation.
pub(crate) unsafe fn in_construct<T: IntLeaf, V: Vt, const EQ: bool>(this: *mut u8, v: T::CV, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        (*pn(this)).condition_column_key = col;
        wr(this, T::VALUE, v);
        in_leaf::<T>(this).init();
        if EQ {
            in_needles::<T>(this).construct();
            wr::<usize>(this, T::NB_NEEDLES, 0);
            wr::<u8>(this, T::IE + IE_SIZE, 0);
        }
        wr(this, 0, V::vt());
    }
}
/// `IntegerNode<L, Equal>(ColKey, const Mixed* begin, const Mixed* end)`
///
/// # Safety
/// `this` is storage for a `IntegerNode` of this instantiation; `begin..end` is a range of live `Mixed`s.
pub(crate) unsafe fn in_construct_list<T: IntLeaf, V: Vt>(this: *mut u8, col: i64, begin: *const Mixed, end: *const Mixed) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        // BaseType(realm::npos, col)
        in_construct::<T, V, true>(this, T::cv_int(-1), col);
        let g = CtorGuard { this, dtor: |p| in_destroy::<T, V, true>(p) };
        let set = in_needles::<T>(this);
        let mut it = begin;
        while it != end {
            let m = &*it;
            if m.m_type == 0 {
                if let Some(n) = T::cv_null() {
                    set.insert(n);
                    it = it.add(1);
                    continue;
                }
            }
            if m.m_type == (L::DataType_Int + 1) as u32 {
                set.insert(T::cv_int(m.w[0] as i64));
            } else if m.m_type == (L::DataType_Double + 1) as u32 {
                let d = f64::from_bits(m.w[0]);
                let i = cvtt_i64(d);
                if d == i as f64 {
                    set.insert(T::cv_int(i));
                }
            }
            it = it.add(1);
        }
        g.disarm();
    }
}
/// # Safety
/// `this` points to a live `IntegerNode<Equal>` of this leaf type with its table set.
pub(crate) unsafe fn in_eq_init<T: IntLeaf>(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        in_base_init(this, will_query_ranges);
        let nb = in_needles::<T>(this).len();
        wr::<usize>(this, T::NB_NEEDLES, nb);
        if v_has_search_index(this) && nb == 0 {
            let index = table_get_search_index(Table::from_ptr(const_arrow(this)), cond_col(this));
            opt_ie_assign_default(this.add(T::IE));
            index_evaluator_init(this.add(T::IE), index, T::mixed(in_value::<T>(this)));
            (*pn(this)).dt = 0.0f64;
        }
    }
}
/// # Safety
/// `this` and `other` point to live `IntegerNode<Equal>` of this leaf types.
pub(crate) unsafe fn in_eq_do_consume_condition<T: IntLeaf>(this: *mut u8, other: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let set = in_needles::<T>(this);
        if set.len() == 0 {
            set.insert(in_value::<T>(this));
        }
        let oset = in_needles::<T>(other);
        if oset.len() == 0 {
            set.insert(in_value::<T>(other));
        } else {
            oset.for_each(|v| set.insert(v));
        }
        true
    }
}
/// # Safety
/// `this` points to a live `IntegerNode<Equal>` of this leaf type.
pub(crate) unsafe fn in_eq_has_search_index(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        has_general_index(this)
    }
}
/// # Safety
/// `this` points to a live `IntegerNode<Equal>` of this leaf type.
pub(crate) unsafe fn in_eq_index_based_keys<T: IntLeaf>(this: *mut u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        opt_ie_ptr(this.add(T::IE))
    }
}
/// `find_first_haystack<22>` / `find_all_haystack<22>`: a linear scan of the
/// set in bucket order below 22 needles, a hash lookup from 22 up.
///
/// # Safety
/// `set` points to a valid set.
unsafe fn haystack_hit<K: HKey>(set: HSet<K>, e: &K) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if set.len() < 22 {
            let mut n = set.first();
            while !n.is_null() {
                if HSet::<K>::value(n).eq(e) {
                    return true;
                }
                n = HSet::<K>::next(n);
            }
            false
        } else {
            set.contains(e)
        }
    }
}
/// # Safety
/// `this` points to a live `IntegerNode<Equal>` of this leaf type, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn in_eq_find_first_local<T: IntLeaf>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if start < end {
            if rd::<usize>(this, T::NB_NEEDLES) != 0 {
                let set = in_needles::<T>(this);
                let leaf = in_leaf::<T>(this).ptr();
                for i in start..end {
                    if haystack_hit(set, &T::key(leaf, i)) {
                        return i;
                    }
                }
                return NPOS;
            } else if opt_ie_engaged(this.add(T::IE)) {
                return index_evaluator_do_search_index(this.add(T::IE), cluster_of(this), start, end);
            } else {
                return T::find_first::<super::cond::Equal>(in_leaf::<T>(this).ptr(), in_value::<T>(this), start, end);
            }
        }
        NPOS
    }
}
/// # Safety
/// `this` points to a live `IntegerNode<Equal>` of this leaf type, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn in_eq_find_all_local<T: IntLeaf>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if rd::<usize>(this, T::NB_NEEDLES) != 0 {
            let set = in_needles::<T>(this);
            let leaf = in_leaf::<T>(this).ptr();
            let st: *mut u8 = (*pn(this)).state;
            for i in start..end {
                if haystack_hit(set, &T::key(leaf, i)) {
                    state_match(st, i);
                }
            }
            return end;
        }
        in_find_all_local::<T, super::cond::Equal>(this, start, end)
    }
}
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `IntegerNode<Equal>` of this leaf type; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn in_eq_describe<T: IntLeaf>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut col = Str::new();
        describe_col(col.ptr(), this, state);
        let gcol = StringGuard(col.ptr());
        let set = in_needles::<T>(this.cast_mut());
        if set.len() == 0 {
            // col_descr + " " + Equal::description() + " " + print_value(m_value)
            let mut v = Str::new();
            T::print(v.ptr(), in_value::<T>(this));
            let gv = StringGuard(v.ptr());
            let mut d = Str::new();
            desc::<super::cond::Equal>(d.ptr());
            let gd = StringGuard(d.ptr());
            let mut t1 = Str::new();
            crate::db::s_concat(t1.ptr(), s_bytes(col.ptr()), b" ");
            let g1 = StringGuard(t1.ptr());
            let mut t2 = Str::new();
            crate::query_expression::s_plus_rr(t2.ptr(), t1.ptr(), d.ptr());
            let g2 = StringGuard(t2.ptr());
            crate::serializer::s_append(t2.ptr(), b" ");
            let mut t3 = Str::new();
            s_move_construct(t3.ptr(), t2.ptr());
            let g3 = StringGuard(t3.ptr());
            crate::query_expression::s_plus_rr(ret, t3.ptr(), v.ptr());
            drop(g3);
            drop(g2);
            drop(g1);
            drop(gd);
            drop(gv);
        } else {
            let mut list = Str::new();
            crate::serializer::s_init_empty(list.ptr());
            let gl = StringGuard(list.ptr());
            let mut is_first = true;
            set.for_each(|k| {
                in_list_item(list.ptr(), is_first, |s| T::print(s, k));
                is_first = false;
            });
            let args = [Printable::std_string(col.ptr()), Printable::std_string(list.ptr())];
            util_format(ret, c"%1 IN {%2}", &args);
            drop(gl);
        }
        drop(gcol);
        ret
    }
}

// ---------------------------------------------------------------------------
// BetweenNode<L> (L = ArrayInteger | ArrayIntNull | ArrayTimestamp)
// ---------------------------------------------------------------------------

pub(crate) trait BetweenLeaf: LeafT {
    type CV: Copy;
    const FROM: usize;
    const TO: usize;
    const LEAF: usize;
    const SIZE_NODE: usize;
    fn is_null(v: &Self::CV) -> bool;
    /// The first element in `from..=to` within `start..end`.
    ///
    /// # Safety
    /// `leaf` points to an initialized leaf of this type; `start..end` is within it.
    unsafe fn find(leaf: *const u8, from: Self::CV, to: Self::CV, start: usize, end: usize) -> usize;
    /// `print_value(v)` into `ret`.
    ///
    /// # Safety
    /// `ret` is storage for a `std::string`.
    unsafe fn print(ret: *mut u8, v: Self::CV);
}
impl BetweenLeaf for LInt {
    type CV = i64;
    const FROM: usize = L::BetweenInt_m_from;
    const TO: usize = L::BetweenInt_m_to;
    const LEAF: usize = L::BetweenInt_m_leaf;
    const SIZE_NODE: usize = L::BetweenInt_SIZE;
    fn is_null(_: &i64) -> bool {
        false
    }
    unsafe fn find(leaf: *const u8, from: i64, to: i64, start: usize, end: usize) -> usize {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            int_find_first_in_range(leaf, from, to, start, end)
        }
    }
    unsafe fn print(ret: *mut u8, v: i64) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            print_value_long(ret, v);
        }
    }
}
impl BetweenLeaf for LIntNull {
    type CV = i64;
    const FROM: usize = L::BetweenNull_m_from;
    const TO: usize = L::BetweenNull_m_to;
    const LEAF: usize = L::BetweenNull_m_leaf;
    const SIZE_NODE: usize = L::BetweenNull_SIZE;
    fn is_null(_: &i64) -> bool {
        false
    }
    unsafe fn find(leaf: *const u8, from: i64, to: i64, start: usize, end: usize) -> usize {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            int_null_find_first_in_range(leaf, from, to, start, end)
        }
    }
    unsafe fn print(ret: *mut u8, v: i64) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            print_value_long(ret, v);
        }
    }
}
impl BetweenLeaf for LTimestamp {
    type CV = Timestamp;
    const FROM: usize = L::BetweenTs_m_from;
    const TO: usize = L::BetweenTs_m_to;
    const LEAF: usize = L::BetweenTs_m_leaf;
    const SIZE_NODE: usize = L::BetweenTs_SIZE;
    fn is_null(v: &Timestamp) -> bool {
        v.is_null
    }
    unsafe fn find(leaf: *const u8, from: Timestamp, to: Timestamp, start: usize, end: usize) -> usize {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            crate::array_timestamp::find_first_in_range(leaf.cast_mut(), from, to, start, end)
        }
    }
    unsafe fn print(ret: *mut u8, v: Timestamp) {
        // SAFETY: the trait method's contract (see its `# Safety`).
        unsafe {
            crate::serializer::print_value_timestamp(ret, v.seconds as u64, v.nanoseconds as u32 as u64 | (v.is_null as u64) << 32);
        }
    }
}

#[inline]
/// # Safety
/// `this` points to a live `BetweenNode` of this leaf type.
unsafe fn bt_leaf<T: BetweenLeaf>(this: *mut u8) -> OptLeaf<T> {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        OptLeaf::at(this.add(<T as BetweenLeaf>::LEAF))
    }
}
/// # Safety
/// `this` points to a live `BetweenNode` of this leaf type, not used again.
unsafe fn bt_destroy<T: BetweenLeaf, V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        wr(this, 0, V::vt());
        bt_leaf::<T>(this).reset();
        parent_destroy(this);
    }
}
/// # Safety
/// `this` points to a live `BetweenNode` of this leaf type, not used again.
pub(crate) unsafe fn bt_d1<T: BetweenLeaf, V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bt_destroy::<T, V>(this)
    }
}
/// # Safety
/// `this` points to a live, `operator new`-allocated `BetweenNode` of this leaf type, not used again.
pub(crate) unsafe fn bt_d0<T: BetweenLeaf, V: Vt>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bt_destroy::<T, V>(this);
        operator_delete(this, T::SIZE_NODE);
    }
}
/// # Safety
/// `this` points to a live `BetweenNode` of this leaf type with its table and cluster set.
pub(crate) unsafe fn bt_cluster_changed<T: BetweenLeaf>(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        leaf_changed(this, bt_leaf::<T>(this))
    }
}
/// # Safety
/// `this` points to a live `BetweenNode` of this leaf type with its table set.
pub(crate) unsafe fn bt_init(this: *mut u8, will_query_ranges: bool) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_init(this, will_query_ranges);
        (*pn(this)).dt = 0.25f64;
    }
}
/// # Safety
/// `this` points to a live `BetweenNode` of this leaf type, initialized, with its leaf set; `start..end` is within the leaf.
pub(crate) unsafe fn bt_find_first_local<T: BetweenLeaf>(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        T::find(bt_leaf::<T>(this).ptr(), rd(this, T::FROM), rd(this, T::TO), start, end)
    }
}
/// `col + " between {" + print_value(m_from) + ", " + print_value(m_to) + "}"`
///
/// # Safety
/// `ret` is storage for a `std::string`. `this` points to a live `BetweenNode` of this leaf type; `state` to a live `util::serializer::SerialisationState`.
pub(crate) unsafe fn bt_describe<T: BetweenLeaf>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut to = Str::new();
        T::print(to.ptr(), rd(this, T::TO));
        let gto = StringGuard(to.ptr());
        let mut from = Str::new();
        T::print(from.ptr(), rd(this, T::FROM));
        let gfrom = StringGuard(from.ptr());
        let mut col = Str::new();
        describe_col(col.ptr(), this, state);
        let gcol = StringGuard(col.ptr());
        crate::serializer::s_append(col.ptr(), b" between {");
        let mut t1 = Str::new();
        s_move_construct(t1.ptr(), col.ptr());
        let g1 = StringGuard(t1.ptr());
        let mut t2 = Str::new();
        crate::query_expression::s_plus_rr(t2.ptr(), t1.ptr(), from.ptr());
        let g2 = StringGuard(t2.ptr());
        crate::serializer::s_append(t2.ptr(), b", ");
        let mut t3 = Str::new();
        s_move_construct(t3.ptr(), t2.ptr());
        let g3 = StringGuard(t3.ptr());
        let mut t4 = Str::new();
        crate::query_expression::s_plus_rr(t4.ptr(), t3.ptr(), to.ptr());
        let g4 = StringGuard(t4.ptr());
        crate::serializer::s_append(t4.ptr(), b"}");
        s_move_construct(ret, t4.ptr());
        drop(g4);
        drop(g3);
        drop(g2);
        drop(g1);
        drop(gcol);
        drop(gfrom);
        drop(gto);
        ret
    }
}
/// # Safety
/// `ret` is storage for a `std::unique_ptr<ParentNode>`. `this` points to a live `BetweenNode` of this leaf type.
pub(crate) unsafe fn bt_clone<T: BetweenLeaf, V: Vt>(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        clone_with(ret, T::SIZE_NODE, |p| {
            parent_node_c1(p, this);
            wr::<T::CV>(p, T::FROM, rd(this, T::FROM));
            wr::<T::CV>(p, T::TO, rd(this, T::TO));
            bt_leaf::<T>(p).init();
            wr(p, 0, V::vt());
        })
    }
}
/// `BetweenNode(from, to, ColKey)`: throws `InvalidArgument` on a null bound.
///
/// # Safety
/// `this` is storage for a `BetweenNode` of this leaf type.
pub(crate) unsafe fn bt_construct<T: BetweenLeaf, V: Vt>(this: *mut u8, from: T::CV, to: T::CV, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        parent_default_construct(this);
        (*pn(this)).condition_column_key = col;
        wr(this, T::FROM, from);
        wr(this, T::TO, to);
        bt_leaf::<T>(this).init();
        wr(this, 0, V::vt());
        if T::is_null(&from) || T::is_null(&to) {
            let _g = CtorGuard { this, dtor: |p| bt_destroy::<T, V>(p) };
            crate::tokenizer::throw_invalid_argument(b"'from' or 'to' must not be null");
        }
    }
}
