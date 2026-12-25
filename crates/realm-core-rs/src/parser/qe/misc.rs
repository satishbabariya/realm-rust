//! The remaining inline members of query_expression.hpp classes that
//! driver.o instantiates: `TrueExpression`, `BacklinkCount<Int>`,
//! `SubQueryCount`, the `Constant*Value` clones and the
//! `ConstantStringValue` constructor, plus a few header one-liners
//! (`Expression::init`, `ObjPropertyBase::has_path`,
//! `Allocator::get_instance_version`).

use super::sub::LocalVb;
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::query_engine::{rd, s_append, s_bytes, std_string_dispose, std_string_from_bytes, wr, CxxVec, LocalString, StringGuard, TableRef};
use crate::query_expression::columns::{arrow, get_links, idx_row, key_at};
use crate::query_expression::{
    describe_columns, link_map_collect_dependencies, link_map_copy_c1, link_map_map_links_row, link_map_set_base_table,
    link_map_set_cluster, lm_base_table, lm_target_table, s_plus_rr, vb_assign, vb_init, vb_set_int, LinkFn, LocalObj,
    NewGuard, VALUE_SEPARATOR, VB_CACHE, VB_FIRST, VB_SIZE,
};

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm3Obj18get_backlink_countEv"]
    fn obj_get_backlink_count(this: *const u8) -> usize;
    #[link_name = "_ZN5realm5QueryC1ERKS0_"]
    fn query_copy_c1(this: *mut u8, other: *const u8);
    #[link_name = "_ZN5realm5QueryD1Ev"]
    fn query_d1(this: *mut u8);
    #[link_name = "_ZNK5realm5Query4initEv"]
    fn query_init(this: *const u8);
    #[link_name = "_ZNK5realm5Query11eval_objectERKNS_3ObjE"]
    fn query_eval_object(this: *const u8, obj: *const u8) -> bool;
    #[link_name = "_ZNK5realm5Query15get_descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
    fn query_get_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8;
    #[link_name = "_ZN5realm5Query9set_tableENS_8TableRefE"]
    fn query_set_table(this: *mut u8, t: TableRef);
    #[link_name = "_ZN5realm4util10serializer18SerialisationState17get_variable_nameB5cxx11ENS_13ConstTableRefE"]
    fn state_get_variable_name(ret: *mut u8, state: *mut u8, t: TableRef) -> *mut u8;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
    #[link_name = "_Znam"]
    fn operator_new_array(n: usize) -> *mut u8;
}

// ---------------------------------------------------------------------------
// Header one-liners
// ---------------------------------------------------------------------------

/// `virtual double Expression::init() { return 50.0; }`
pub(crate) fn expression_init() -> f64 {
    50.0
}
/// `Allocator::get_instance_version()`: the relaxed atomic counter.
pub(crate) unsafe fn allocator_get_instance_version(this: *const u8) -> u64 {
    (*(this.add(L::Allocator_m_instance_versioning_counter) as *const core::sync::atomic::AtomicU64))
        .load(core::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// TrueExpression
// ---------------------------------------------------------------------------

pub(crate) fn true_find_first(start: usize, end: usize) -> usize {
    if start != end {
        start
    } else {
        usize::MAX
    }
}
pub(crate) unsafe fn true_description(ret: *mut u8) -> *mut u8 {
    std_string_from_bytes(ret, b"TRUEPREDICATE");
    ret
}
pub(crate) unsafe fn true_clone(ret: *mut *mut u8, vp: *const u8) -> *mut *mut u8 {
    let p = operator_new(8);
    wr::<*const u8>(p, 0, vp);
    *ret = p;
    ret
}

// ---------------------------------------------------------------------------
// BacklinkCount<Int>
// ---------------------------------------------------------------------------

const BLC_CLUSTER: usize = 8;
const BLC_LM: usize = 0x10;
const BLC_SIZE: usize = 0xe0;

#[inline]
unsafe fn blc_lm(this: *const u8) -> *mut u8 {
    this.add(BLC_LM) as *mut u8
}
/// `m_link_map.has_links()`: `m_link_column_keys.size() > 0`.
#[inline]
unsafe fn has_links(lm: *const u8) -> bool {
    let v = &*(lm.add(crate::query_engine::strings::LM_KEYS) as *const CxxVec<{ crate::query_engine::strings::ECK_SIZE }>);
    v.begin != v.end
}

/// The `FunctionRef` trampoline of `count_all_backlinks`' lambda, which
/// captures `size_t& count` and `const Table*& table`.
#[export_name = "_ZZN5realm4util11FunctionRefIFbNS_6ObjKeyEEEC4IZNKS_7LinkMap19count_all_backlinksEmEUlS2_E_EEOT_ENUlPvS2_E_4_FUNESA_S2_"]
pub unsafe extern "C-unwind" fn count_all_backlinks_fun(obj: *mut u8, key: i64) -> bool {
    let count: *mut usize = rd(obj, 0);
    let table: *const *const u8 = rd(obj, 8);
    let o = LocalObj::get(*table, key);
    *count += obj_get_backlink_count(o.ptr());
    true
}
/// `size_t LinkMap::count_all_backlinks(size_t row) const`
unsafe fn count_all_backlinks(lm: *const u8, row: usize) -> usize {
    let mut count: usize = 0;
    let table: *const u8 = lm_target_table(lm).ptr;
    let mut cap: [*mut u8; 2] = [(&raw mut count).cast(), (&raw const table) as *mut u8];
    link_map_map_links_row(lm, 0, row, LinkFn { obj: cap.as_mut_ptr().cast(), cb: count_all_backlinks_fun });
    count
}

pub(crate) unsafe fn blc_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(BLC_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, vp);
    wr::<usize>(p, BLC_CLUSTER, 0);
    link_map_copy_c1(blc_lm(p), blc_lm(this));
    *ret = g.release();
    ret
}
pub(crate) unsafe fn blc_get_base_table(this: *const u8) -> TableRef {
    lm_base_table(blc_lm(this))
}
pub(crate) unsafe fn blc_set_base_table(this: *mut u8, t: TableRef) {
    link_map_set_base_table(blc_lm(this), t)
}
pub(crate) unsafe fn blc_set_cluster(this: *mut u8, cluster: *const u8) {
    if has_links(blc_lm(this)) {
        link_map_set_cluster(blc_lm(this), cluster);
    } else {
        wr::<*const u8>(this, BLC_CLUSTER, cluster);
    }
}
pub(crate) unsafe fn blc_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(blc_lm(this), tables)
}
pub(crate) unsafe fn blc_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let lm = blc_lm(this);
    let count = if has_links(lm) {
        count_all_backlinks(lm, idx_row(index))
    } else {
        let base = lm_base_table(lm);
        let t = arrow(&base);
        let cluster: *const u8 = rd(this, BLC_CLUSTER);
        let key = crate::cluster::get_real_key(cluster, idx_row(index));
        let o = LocalObj::get(t, key);
        obj_get_backlink_count(o.ptr())
    };
    // destination = Value<int64_t>(count)
    vb_init(dest, false, 1);
    vb_set_int(dest, 0, count as i64);
}
/// `[describe_columns(m_link_map, ColKey()) + "."] + "@links.@count"`
pub(crate) unsafe fn blc_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    std_string_from_bytes(ret, b"");
    let g = StringGuard(ret);
    let lm = blc_lm(this);
    if has_links(lm) {
        let mut t = LocalString::new();
        describe_columns(t.ptr(), state, lm, L::ColKey_null_value);
        let gt = StringGuard(t.ptr());
        s_append(t.ptr(), VALUE_SEPARATOR);
        s_append(ret, s_bytes(t.ptr()));
        drop(gt);
    }
    s_append(ret, b"@links.@count");
    core::mem::forget(g);
    ret
}

// ---------------------------------------------------------------------------
// SubQueryCount
// ---------------------------------------------------------------------------

const SQC_QUERY: usize = 8;
const SQC_LM: usize = 0x90;
const SQC_INIT: usize = 0x160;
const SQC_SIZE: usize = 0x168;
const _: () = assert!(SQC_QUERY + L::Query_SIZE == SQC_LM);

#[inline]
unsafe fn sqc_lm(this: *const u8) -> *mut u8 {
    this.add(SQC_LM) as *mut u8
}

pub(crate) unsafe fn sqc_get_base_table(this: *const u8) -> TableRef {
    lm_base_table(sqc_lm(this))
}
/// `m_link_map.set_base_table(table);
/// m_query.set_table(m_link_map.get_target_table().cast_away_const());`
pub(crate) unsafe fn sqc_set_base_table(this: *mut u8, t: TableRef) {
    link_map_set_base_table(sqc_lm(this), t);
    query_set_table(this.add(SQC_QUERY), lm_target_table(sqc_lm(this)));
}
pub(crate) unsafe fn sqc_set_cluster(this: *mut u8, cluster: *const u8) {
    link_map_set_cluster(sqc_lm(this), cluster)
}
pub(crate) unsafe fn sqc_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(sqc_lm(this), tables)
}
pub(crate) unsafe fn sqc_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let lm = sqc_lm(this);
    let links = get_links(lm, idx_row(index));
    if rd::<u8>(this, SQC_INIT) == 0 {
        query_init(this.add(SQC_QUERY));
        wr::<u8>(this, SQC_INIT, 1);
    }
    let mut count: usize = 0;
    for i in 0..links.0.len() {
        let t = lm_target_table(lm);
        let o = LocalObj::get(arrow(&t), key_at(&links, i));
        count += query_eval_object(this.add(SQC_QUERY), o.ptr()) as usize;
    }
    // destination = Value<int64_t>(count)
    let mut v = LocalVb::new();
    let vb = v.init();
    vb_set_int(vb, 0, count as i64);
    vb_assign(dest, vb);
    drop(links);
}

/// `std::vector<std::string>::push_back(s)` (copy), growing through
/// `_M_realloc_insert` (`size + max(size, 1)`; the new element is built
/// first, then the old ones are moved over).
unsafe fn string_vec_push(v: &mut CxxVec<32>, s: &[u8]) {
    if v.end != v.cap {
        std_string_from_bytes(v.end, s);
        v.end = v.end.add(32);
        return;
    }
    const MAX: usize = isize::MAX as usize / 32;
    let n = v.len();
    if n == MAX {
        throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = n + n.max(1);
    if len < n || len > MAX {
        len = MAX;
    }
    let nb = operator_new(len * 32);
    struct G(*mut u8, usize);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, self.1) }
        }
    }
    let g = G(nb, len * 32);
    std_string_from_bytes(nb.add(n * 32), s);
    core::mem::forget(g);
    for i in 0..n {
        crate::serializer::s_move_construct(nb.add(i * 32), v.begin.add(i * 32));
    }
    v.free_storage();
    v.begin = nb;
    v.end = nb.add((n + 1) * 32);
    v.cap = nb.add(len * 32);
}

/// `"SUBQUERY(" + target + ", " + var_name + ", " + m_query.get_description(state)
/// + ")" + "." + "@count"`, with `var_name` on the state's prefix list while
/// the query is described.
pub(crate) unsafe fn sqc_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let lm = sqc_lm(this);
    let mut target = LocalString::new();
    describe_columns(target.ptr(), state, lm, L::ColKey_null_value);
    let gt = StringGuard(target.ptr());
    let mut var_name = LocalString::new();
    state_get_variable_name(var_name.ptr(), state, lm_base_table(lm));
    let gv = StringGuard(var_name.ptr());
    let list = &mut *(state.add(L::SerialisationState_subquery_prefix_list) as *mut CxxVec<32>);
    string_vec_push(list, s_bytes(var_name.ptr()));
    let mut qd = LocalString::new();
    query_get_description(qd.ptr(), this.add(SQC_QUERY), state);
    let gq = StringGuard(qd.ptr());
    // "SUBQUERY(" + target: reserve, then both appends.
    let mut a = LocalString::new();
    crate::serializer::s_init_empty(a.ptr());
    let ga = StringGuard(a.ptr());
    crate::serializer::string_reserve(a.ptr(), 9 + crate::serializer::s_len(target.ptr()));
    s_append(a.ptr(), b"SUBQUERY(");
    s_append(a.ptr(), s_bytes(target.ptr()));
    s_append(a.ptr(), b", ");
    s_append(a.ptr(), s_bytes(var_name.ptr()));
    s_append(a.ptr(), b", ");
    let mut b = LocalString::new();
    s_plus_rr(b.ptr(), a.ptr(), qd.ptr());
    let gb = StringGuard(b.ptr());
    s_append(b.ptr(), b")");
    s_append(b.ptr(), VALUE_SEPARATOR);
    s_append(b.ptr(), b"@count");
    crate::serializer::s_move_construct(ret, b.ptr());
    // state.subquery_prefix_list.pop_back()
    list.end = list.end.sub(32);
    std_string_dispose(list.end);
    drop(gb);
    drop(ga);
    drop(gq);
    drop(gv);
    drop(gt);
    ret
}
/// `make_subexpr<SubQueryCount>(*this)`: `m_initialized` starts false.
pub(crate) unsafe fn sqc_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(SQC_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, vp);
    query_copy_c1(p.add(SQC_QUERY), this.add(SQC_QUERY));
    struct Qg(*mut u8);
    impl Drop for Qg {
        fn drop(&mut self) {
            unsafe { query_d1(self.0) }
        }
    }
    let qg = Qg(p.add(SQC_QUERY));
    link_map_copy_c1(sqc_lm(p), sqc_lm(this));
    core::mem::forget(qg);
    wr::<u8>(p, SQC_INIT, 0);
    *ret = g.release();
    ret
}

// ---------------------------------------------------------------------------
// Constant*Value
// ---------------------------------------------------------------------------

/// `Value<T>()` for the non-integer `T`: the whole `Value` zeroed, then one
/// null value in the cache.
unsafe fn value_zeroed(p: *mut u8, vp: *const u8) {
    core::ptr::write_bytes(p, 0, 0xe3);
    let vb = p.add(8);
    wr::<*mut u8>(vb, VB_FIRST, vb.add(VB_CACHE));
    wr::<usize>(vb, VB_SIZE, 1);
    wr::<*const u8>(p, 0, vp);
}
/// `set(0, v)` of the single cached value.
unsafe fn set0(p: *mut u8, t: u32, w0: u64, w1: u64) {
    let q: *mut u8 = rd(p.add(8), VB_FIRST);
    wr::<u32>(q, 0, t);
    wr::<u64>(q, 8, w0);
    wr::<u64>(q, 16, w1);
}
struct ValueGuard(*mut u8, usize);
impl Drop for ValueGuard {
    fn drop(&mut self) {
        unsafe {
            crate::query_expression::vb_dealloc(self.0.add(8));
            operator_delete(self.0, self.1);
        }
    }
}

const CSV_STRING: usize = 0xe8;
const CSV_ENGAGED: usize = 0x108;
const CSV_SIZE: usize = 0x110;
const MT_STRING: u32 = 3;
const MT_BINARY: u32 = 5;
const MT_GEOSPATIAL: u32 = 23;

/// `ConstantStringValue(const StringData& string)`
pub(crate) unsafe fn csv_construct(this: *mut u8, sd: *const [usize; 2], vp: *const u8) {
    value_zeroed(this, vp);
    let data = (*sd)[0] as *const u8;
    if data.is_null() {
        wr::<u8>(this, CSV_ENGAGED, 0);
        return;
    }
    std_string_from_bytes(this.add(CSV_STRING), core::slice::from_raw_parts(data, (*sd)[1]));
    wr::<u8>(this, CSV_ENGAGED, 1);
    let s = this.add(CSV_STRING);
    set0(this, MT_STRING, crate::serializer::s_ptr(s) as u64, crate::serializer::s_len(s) as u64);
}
pub(crate) unsafe fn csv_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let p = operator_new(CSV_SIZE);
    let g = ValueGuard(p, CSV_SIZE);
    value_zeroed(p, vp);
    wr::<u8>(p, CSV_ENGAGED, 0);
    if rd::<u8>(this, CSV_ENGAGED) != 0 {
        std_string_from_bytes(p.add(CSV_STRING), s_bytes(this.add(CSV_STRING)));
        wr::<u8>(p, CSV_ENGAGED, 1);
        let s = p.add(CSV_STRING);
        set0(p, MT_STRING, crate::serializer::s_ptr(s) as u64, crate::serializer::s_len(s) as u64);
    }
    core::mem::forget(g);
    *ret = p;
    ret
}

const CBV_DATA: usize = 0xe8;
const CBV_LEN: usize = 0xf0;
const CBV_SIZE: usize = 0xf8;
/// `new ConstantBinaryValue(bin)`: the bytes copied into an owned buffer
/// (value-initialized first, as `make_unique<char[]>`), the value set to it.
pub(crate) unsafe fn cbv_new(data: *const u8, n: usize, vp: *const u8) -> *mut u8 {
    let p = operator_new(CBV_SIZE);
    let g = ValueGuard(p, CBV_SIZE);
    value_zeroed(p, vp);
    wr::<usize>(p, CBV_DATA, 0);
    wr::<usize>(p, CBV_LEN, n);
    if !data.is_null() {
        let b = operator_new_array(n);
        core::ptr::write_bytes(b, 0, n);
        wr::<*mut u8>(p, CBV_DATA, b);
        core::ptr::copy_nonoverlapping(data, b, n);
        set0(p, MT_BINARY, b as u64, n as u64);
    }
    core::mem::forget(g);
    p
}
/// `new ConstantMixedList(n)`: `Value()`, `n` empty buffer strings, then
/// `init(true, n)`.
pub(crate) unsafe fn cml_new(n: usize, vp: *const u8) -> *mut u8 {
    let p = operator_new(CML_SIZE);
    let g = ValueGuard(p, CML_SIZE);
    value_zeroed(p, vp);
    if n > isize::MAX as usize / 32 {
        throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast());
    }
    let v = &mut *(p.add(CML_BUF) as *mut CxxVec<32>);
    *v = CxxVec::new();
    if n != 0 {
        let b = operator_new(n * 32);
        v.begin = b;
        v.cap = b.add(n * 32);
        for i in 0..n {
            crate::serializer::s_init_empty(b.add(i * 32));
        }
        v.end = v.cap;
    }
    // The buffer strings are empty (local storage), so only the vector's
    // storage needs freeing if `init` throws.
    struct BufGuard(*mut CxxVec<32>);
    impl Drop for BufGuard {
        fn drop(&mut self) {
            unsafe { (*self.0).free_storage() }
        }
    }
    let bg = BufGuard(v);
    crate::query_expression::vb_init(p.add(8), true, n);
    core::mem::forget(bg);
    core::mem::forget(g);
    p
}
/// `ConstantMixedList::set(n, val)`: the value, then pointed at its buffer.
pub(crate) unsafe fn cml_set(p: *mut u8, i: usize, m: *const u8) {
    crate::query_expression::vb_set_mixed(p.add(8), i, m);
    let first: *mut u8 = rd(p.add(8), VB_FIRST);
    let v = &*(p.add(CML_BUF) as *const CxxVec<32>);
    crate::mixed::use_buffer(first.add(i * 24).cast(), v.begin.add(i * 32));
}
pub(crate) const CSV_SIZE_PUB: usize = CSV_SIZE;
pub(crate) unsafe fn cbv_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let p = operator_new(CBV_SIZE);
    let g = ValueGuard(p, CBV_SIZE);
    value_zeroed(p, vp);
    let data: *const u8 = rd(this, CBV_DATA);
    let n: usize = rd(this, CBV_LEN);
    wr::<usize>(p, CBV_DATA, 0);
    wr::<usize>(p, CBV_LEN, n);
    if !data.is_null() {
        let b = operator_new_array(n);
        wr::<*mut u8>(p, CBV_DATA, b);
        core::ptr::copy_nonoverlapping(data, b, n);
        set0(p, MT_BINARY, b as u64, n as u64);
    }
    core::mem::forget(g);
    *ret = p;
    ret
}
const CML_BUF: usize = 0xe8;
const CML_SIZE: usize = 0x100;
/// `new ConstantMixedList(*this)`: the values copied, a fresh empty buffer
/// string per value, each value re-pointed at its buffer.
pub(crate) unsafe fn cml_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let p = operator_new(CML_SIZE);
    struct Pg(*mut u8);
    impl Drop for Pg {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, CML_SIZE) }
        }
    }
    let pg = Pg(p);
    super::value::copy_construct(p, this, vp);
    struct Vg(*mut u8);
    impl Drop for Vg {
        fn drop(&mut self) {
            unsafe { crate::query_expression::vb_dealloc(self.0.add(8)) }
        }
    }
    let vg = Vg(p);
    let n: usize = rd(p.add(8), VB_SIZE);
    if n > isize::MAX as usize / 32 {
        throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast());
    }
    let v = &mut *(p.add(CML_BUF) as *mut CxxVec<32>);
    *v = CxxVec::new();
    if n != 0 {
        let b = operator_new(n * 32);
        v.begin = b;
        v.cap = b.add(n * 32);
        for i in 0..n {
            crate::serializer::s_init_empty(b.add(i * 32));
        }
        v.end = v.cap;
    }
    core::mem::forget(vg);
    core::mem::forget(pg);
    let first: *mut u8 = rd(p.add(8), VB_FIRST);
    for i in 0..n {
        crate::mixed::use_buffer(first.add(i * 24).cast(), v.begin.add(i * 32));
    }
    *ret = p;
    ret
}

const CGV_GEO: usize = 0xe8;
const CGV_SIZE: usize = 0x128;
/// `new ConstantGeospatialValue(geo)`
pub(crate) unsafe fn cgv_new(geo: *const u8, vp: *const u8) -> *mut u8 {
    let p = operator_new(CGV_SIZE);
    let g = ValueGuard(p, CGV_SIZE);
    value_zeroed(p, vp);
    super::geo::geospatial_copy(p.add(CGV_GEO), geo);
    core::mem::forget(g);
    if crate::geospatial::geospatial_get_type(p.add(CGV_GEO)) != 0 {
        set0(p, MT_GEOSPATIAL, p.add(CGV_GEO) as u64, 0);
    }
    p
}
pub(crate) unsafe fn cgv_clone(ret: *mut *mut u8, this: *const u8, vp: *const u8) -> *mut *mut u8 {
    let p = operator_new(CGV_SIZE);
    let g = ValueGuard(p, CGV_SIZE);
    value_zeroed(p, vp);
    super::geo::geospatial_copy(p.add(CGV_GEO), this.add(CGV_GEO));
    core::mem::forget(g);
    if crate::geospatial::geospatial_get_type(p.add(CGV_GEO)) != 0 {
        set0(p, MT_GEOSPATIAL, p.add(CGV_GEO) as u64, 0);
    }
    *ret = p;
    ret
}

