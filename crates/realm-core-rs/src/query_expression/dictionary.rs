//! `Columns<Dictionary>`, `DictionarySize` and `ColumnDictionaryKeys`.

use super::columns::*;
use super::*;
use crate::abi::array::ArrayPtr;
use crate::array_string_short::StringData;
use crate::dictionary::tree;
use crate::query_engine::strings::link_map_destroy;

// Columns<Dictionary>: ColumnsCollection<Mixed>, the key type, the
// QueryCtrlBlock.
const CD_KEY_TYPE: usize = L::ColumnsDictionary_m_key_type;
const CD_CTRL: usize = L::ColumnsDictionary_m_ctrl;
const CD_PATH: usize = CD_CTRL + L::QueryCtrlBlock_path;
const CD_MATCHES: usize = CD_CTRL + L::QueryCtrlBlock_matches;
const CD_UNARY_KEYS: usize = CD_CTRL + L::QueryCtrlBlock_path_only_unary_keys;
const CD_ALLOC: usize = CD_CTRL + L::QueryCtrlBlock_alloc;
const CD_GROUP: usize = CD_CTRL + L::QueryCtrlBlock_group;
const CD_SIZE: usize = L::ColumnsDictionary_SIZE;
const _: () = assert!(CD_KEY_TYPE == CC_SIZE && CD_CTRL == 624 && CD_SIZE == 696 && L::QueryCtrlBlock_SIZE == 72);

// ColumnDictionaryKeys
const DK_KEY_TYPE: usize = L::ColumnDictionaryKeys_m_key_type;
const DK_COL: usize = L::ColumnDictionaryKeys_m_column_key;
const DK_LM: usize = L::ColumnDictionaryKeys_m_link_map;
const DK_CMP: usize = L::ColumnDictionaryKeys_m_comparison_type;
const DK_LEAF: usize = L::ColumnDictionaryKeys_m_leaf;
const DK_LEAF_ENGAGED: usize = DK_LEAF + L::ArrayInteger_SIZE;
const DK_LINKS: usize = L::ColumnDictionaryKeys_m_links;
const DK_SIZE: usize = L::ColumnDictionaryKeys_SIZE;
const _: () = assert!(DK_KEY_TYPE == 8 && DK_COL == 16 && DK_LM == 24 && DK_CMP == 232 && DK_LEAF == 240);
const _: () = assert!(DK_LEAF_ENGAGED == 360 && DK_LINKS == 368 && DK_SIZE == 392);

// PathElement (40 bytes: string or int, then the type)
const PE_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_KEY: i32 = 1;
const PE_ALL: i32 = 3;
const _: () = assert!(PE_SIZE == 40 && PE_TYPE == 32);

/// `Mixed` type of a `CollectionType::Dictionary` reference.
const MT_DICTIONARY: u32 = 22;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm10Collection7get_anyERNS0_14QueryCtrlBlockENS_5MixedEm"]
    fn collection_get_any(ctrl: *mut u8, val: Mixed, level: usize);
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any(ret: *mut Mixed, obj: *const u8, col: i64) -> *mut Mixed;
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5_impl28get_collection_size_from_refEmRNS_9AllocatorE"]
    fn get_collection_size_from_ref(r: usize, alloc: *mut u8) -> usize;
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const u8, col: i64) -> *mut u8;
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(this: *mut u8);
    #[link_name = "_ZNK5realm10Dictionary4sizeEv"]
    fn dictionary_size(this: *const u8) -> usize;
    #[link_name = "_ZNK5realm10Dictionary16update_if_neededEv"]
    fn dictionary_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZN5realm9BPlusTreeINS_10StringDataEED1Ev"]
    fn bptree_string_d1(this: *mut u8);
    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_init_from_ref(this: *mut u8, r: usize);
    #[link_name = "_ZNK5realm11ArrayString3getEm"]
    fn array_string_get(this: *const u8, i: usize) -> StringData;
    #[link_name = "_ZNK5realm11ArrayString4sizeEv"]
    fn array_string_size(this: *const u8) -> usize;
}

// ---------------------------------------------------------------------------
// std::vector<PathElement> / std::vector<std::vector<Mixed>>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn pe_type(p: *const u8) -> i32 {
    rd(p, PE_TYPE)
}
/// `PathElement(const PathElement&)`
unsafe fn pe_copy(dst: *mut u8, src: *const u8) {
    let t = pe_type(src);
    wr::<i32>(dst, PE_TYPE, t);
    if t == PE_KEY {
        std_string_from_bytes(dst, s_bytes(src));
    } else {
        wr::<i64>(dst, 0, rd(src, 0));
    }
}
/// `PathElement(PathElement&&)`
unsafe fn pe_move(dst: *mut u8, src: *mut u8) {
    let t = pe_type(src);
    wr::<i32>(dst, PE_TYPE, t);
    if t == PE_KEY {
        s_move_construct(dst, src);
    } else {
        wr::<i64>(dst, 0, rd(src, 0));
    }
}
/// `~PathElement()`
unsafe fn pe_destroy(p: *mut u8) {
    if pe_type(p) == PE_KEY {
        std_string_dispose(p);
    }
}

#[inline]
pub(crate) unsafe fn path_vec<'a>(p: *mut u8) -> &'a mut CxxVec<PE_SIZE> {
    &mut *(p as *mut CxxVec<PE_SIZE>)
}
/// `path.clear()`
unsafe fn path_clear(v: &mut CxxVec<PE_SIZE>) {
    let mut e = v.begin;
    while e != v.end {
        pe_destroy(e);
        e = e.add(PE_SIZE);
    }
    v.end = v.begin;
}
/// `~vector<PathElement>()`
pub(crate) unsafe fn path_destroy(v: &mut CxxVec<PE_SIZE>) {
    path_clear(v);
    v.free_storage();
}
/// `path.emplace_back(...)` with `make` constructing the new element:
/// in place, or `_M_realloc_insert` (new element first, then the old ones
/// moved and destroyed).
unsafe fn path_emplace_back(v: &mut CxxVec<PE_SIZE>, make: impl FnOnce(*mut u8)) {
    if v.end != v.cap {
        make(v.end);
        v.end = v.end.add(PE_SIZE);
        return;
    }
    let size = v.len();
    let max = (isize::MAX as usize) / PE_SIZE;
    if size == max {
        crate::query_engine::throw_length_error(c"vector::_M_realloc_insert".as_ptr().cast());
    }
    let mut len = size + core::cmp::max(size, 1);
    if len < size || len > max {
        len = max;
    }
    let nb = operator_new(len * PE_SIZE);
    struct G(*mut u8, usize);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe { operator_delete(self.0, self.1) }
        }
    }
    let g = G(nb, len * PE_SIZE);
    make(nb.add(size * PE_SIZE));
    core::mem::forget(g);
    for i in 0..size {
        let s = v.begin.add(i * PE_SIZE);
        pe_move(nb.add(i * PE_SIZE), s);
        pe_destroy(s);
    }
    v.free_storage();
    v.begin = nb;
    v.end = nb.add((size + 1) * PE_SIZE);
    v.cap = nb.add(len * PE_SIZE);
}
/// `vector<PathElement>(const vector&)`
pub(crate) unsafe fn path_copy(dst: *mut u8, src: *const u8) {
    let s = &*(src as *const CxxVec<PE_SIZE>);
    let n = s.len();
    let d = path_vec(dst);
    *d = CxxVec::new();
    if n == 0 {
        return;
    }
    let p = operator_new(n * PE_SIZE);
    d.begin = p;
    d.end = p;
    d.cap = p.add(n * PE_SIZE);
    // On unwind: destroy the copied elements and free the buffer.
    let g = PathGuard(dst);
    for i in 0..n {
        pe_copy(p.add(i * PE_SIZE), s.begin.add(i * PE_SIZE));
        d.end = p.add((i + 1) * PE_SIZE);
    }
    core::mem::forget(g);
}
/// Destroys a `vector<PathElement>` on scope exit.
pub(crate) struct PathGuard(pub(crate) *mut u8);
impl Drop for PathGuard {
    fn drop(&mut self) {
        unsafe {
            let v = path_vec(self.0);
            path_destroy(v);
            *v = CxxVec::new();
        }
    }
}
/// Destroys a `vector<vector<Mixed>>` on scope exit.
struct MatchesGuard(*mut u8);
impl Drop for MatchesGuard {
    fn drop(&mut self) {
        unsafe {
            let m = matches_vec(self.0);
            matches_clear(m);
            m.free_storage();
            *m = CxxVec::new();
        }
    }
}

#[inline]
pub(crate) unsafe fn matches_vec<'a>(p: *mut u8) -> &'a mut CxxVec<24> {
    &mut *(p as *mut CxxVec<24>)
}
/// `matches.clear()`
pub(crate) unsafe fn matches_clear(v: &mut CxxVec<24>) {
    let mut e = v.begin;
    while e != v.end {
        (*(e as *mut CxxVec<24>)).free_storage();
        e = e.add(24);
    }
    v.end = v.begin;
}
/// `vector<vector<Mixed>>(const vector&)`
pub(crate) unsafe fn matches_copy(dst: *mut u8, src: *const u8) {
    let s = &*(src as *const CxxVec<24>);
    let n = s.len();
    let d = matches_vec(dst);
    *d = CxxVec::new();
    if n == 0 {
        return;
    }
    let p = operator_new(n * 24);
    d.begin = p;
    d.end = p;
    d.cap = p.add(n * 24);
    let g = MatchesGuard(dst);
    for i in 0..n {
        let inner = &*(s.begin.add(i * 24) as *const CxxVec<24>);
        let bytes = inner.end as usize - inner.begin as usize;
        let mut c = CxxVec::<24>::new();
        if bytes != 0 {
            let q = operator_new(bytes);
            core::ptr::copy_nonoverlapping(inner.begin, q, bytes);
            c.begin = q;
            c.end = q.add(bytes);
            c.cap = c.end;
        }
        (p.add(i * 24) as *mut CxxVec<24>).write(c);
        d.end = p.add((i + 1) * 24);
    }
    core::mem::forget(g);
}

// ---------------------------------------------------------------------------
// Columns<Dictionary>
// ---------------------------------------------------------------------------

/// `Columns<Dictionary>(const Columns&)`: the ColumnsCollection base, the
/// key type, then `m_ctrl`.
unsafe fn cd_copy_construct(p: *mut u8, other: *const u8, kind: CollKind) {
    columns_collection_c2(p, other);
    let g = CcGuard(p);
    let (a, b) = collection_vptrs(kind);
    wr::<*const u8>(p, 0, a);
    wr::<*const u8>(p, CC_CLB, b);
    wr::<i32>(p, CD_KEY_TYPE, rd(other, CD_KEY_TYPE));
    path_copy(p.add(CD_PATH), other.add(CD_PATH));
    let gp = PathGuard(p.add(CD_PATH));
    matches_copy(p.add(CD_MATCHES), other.add(CD_MATCHES));
    core::mem::forget(gp);
    wr::<u8>(p, CD_UNARY_KEYS, rd(other, CD_UNARY_KEYS));
    wr::<*mut u8>(p, CD_ALLOC, rd(other, CD_ALLOC));
    wr::<*mut u8>(p, CD_GROUP, rd(other, CD_GROUP));
    core::mem::forget(g);
}

/// `~Columns<Dictionary>()`: `m_ctrl`, then the ColumnsCollection base.
unsafe fn cd_destroy(p: *mut u8, kind: CollKind) {
    let (a, b) = collection_vptrs(kind);
    wr::<*const u8>(p, 0, a);
    wr::<*const u8>(p, CC_CLB, b);
    let m = matches_vec(p.add(CD_MATCHES));
    matches_clear(m);
    m.free_storage();
    path_destroy(path_vec(p.add(CD_PATH)));
    columns_collection_d2(p);
}

#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEED1Ev"]
pub unsafe extern "C-unwind" fn columns_dictionary_d1(p: *mut u8) {
    cd_destroy(p, CollKind::Dictionary)
}
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEED0Ev"]
pub unsafe extern "C-unwind" fn columns_dictionary_d0(p: *mut u8) {
    cd_destroy(p, CollKind::Dictionary);
    operator_delete(p, CD_SIZE);
}
/// `make_subexpr<Columns<Dictionary>>(*this)`
#[export_name = "_ZNK5realm7ColumnsINS_10DictionaryEE5cloneEv"]
pub unsafe extern "C-unwind" fn columns_dictionary_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(CD_SIZE);
    cd_copy_construct(g.p, this, CollKind::Dictionary);
    *ret = g.release();
    ret
}
/// `ColumnListBase::description(state) + util::to_string(m_ctrl.path)`
#[export_name = "_ZNK5realm7ColumnsINS_10DictionaryEE11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn columns_dictionary_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let mut b = LocalString::new();
    to_string_callback(b.ptr(), this.add(CD_PATH), printable_path_fun);
    let gb = StringGuard(b.ptr());
    let mut a = LocalString::new();
    column_list_base_description(a.ptr(), this.add(CC_CLB), state);
    core::mem::forget(gb);
    plus_strings(ret, &mut a, &mut b);
    ret
}
/// `ColumnsCollection::set_base_table(table); m_ctrl.alloc =
/// &target->get_alloc(); m_ctrl.group = table->get_parent_group();`
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEE14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn columns_dictionary_set_base_table(this: *mut u8, t: TableRef) {
    link_map_set_base_table(cc_lm(this), t);
    let target = lm_target_table(cc_lm(this));
    wr::<*mut u8>(this, CD_ALLOC, arrow(&target));
    wr::<*mut u8>(this, CD_GROUP, table_get_parent_group(arrow(&t)));
}
/// `get_element_length()`: an empty unique_ptr.
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEE18get_element_lengthEv"]
pub unsafe extern "C-unwind" fn columns_dictionary_get_element_length(ret: *mut *mut u8, _this: *mut u8) -> *mut *mut u8 {
    *ret = core::ptr::null_mut();
    ret
}
#[export_name = "_ZThn8_N5realm7ColumnsINS_10DictionaryEE18get_element_lengthEv"]
pub unsafe extern "C-unwind" fn columns_dictionary_get_element_length_thunk(ret: *mut *mut u8, _this: *mut u8) -> *mut *mut u8 {
    *ret = core::ptr::null_mut();
    ret
}
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEE5indexERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn columns_dictionary_index(_this: *mut u8, _pe: *const u8) -> bool {
    false
}
#[export_name = "_ZThn8_N5realm7ColumnsINS_10DictionaryEE5indexERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn columns_dictionary_index_thunk(_this: *mut u8, _pe: *const u8) -> bool {
    false
}
/// `SizeOperator<int64_t> Columns<Dictionary>::size()`:
/// `new DictionarySize(*this)` in a SizeOperator.
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEE4sizeEv"]
pub unsafe extern "C-unwind" fn columns_dictionary_size(ret: *mut u8, this: *mut u8) -> *mut u8 {
    let g = NewGuard::new(CD_SIZE);
    cd_copy_construct(g.p, this, CollKind::DictionarySize);
    size_operator_construct(ret, g.release());
    ret
}
#[export_name = "_ZThn8_N5realm7ColumnsINS_10DictionaryEE4sizeEv"]
pub unsafe extern "C-unwind" fn columns_dictionary_size_thunk(ret: *mut u8, this: *mut u8) -> *mut u8 {
    columns_dictionary_size(ret, this.sub(8))
}

/// `void Columns<Dictionary>::init_path(const PathElement*, const PathElement*)`
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEE9init_pathEPKNS_11PathElementES5_"]
pub unsafe extern "C-unwind" fn columns_dictionary_init_path(this: *mut u8, mut begin: *const u8, end: *const u8) {
    let path = path_vec(this.add(CD_PATH));
    path_clear(path);
    wr::<u8>(this, CD_UNARY_KEYS, 1);
    while begin != end {
        if pe_type(begin) == PE_ALL {
            wr::<u8>(this, CD_UNARY_KEYS, 0);
        }
        // emplace_back(std::move(*begin)) of a const element: a copy.
        let b = begin;
        path_emplace_back(path, |d| pe_copy(d, b));
        begin = begin.add(PE_SIZE);
    }
    if path.len() == 0 {
        wr::<u8>(this, CD_UNARY_KEYS, 0);
        path_emplace_back(path, |d| {
            wr::<i64>(d, 0, 0);
            wr::<i32>(d, PE_TYPE, PE_ALL);
        });
    }
}

/// `void Columns<Dictionary>::evaluate(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEE8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn columns_dictionary_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let ctrl = this.add(CD_CTRL);
    let matches = matches_vec(this.add(CD_MATCHES));
    if idx_initialize(index) {
        matches_clear(matches);
        let lm = cc_lm(this);
        if lm_nb_hops(lm) > 0 {
            let links = get_links(lm, rd(index, IDX_ROW));
            let sz = links.0.len();
            if !lm_only_unary(lm) {
                wr::<u8>(this, CD_UNARY_KEYS, 0);
            }
            for t in 0..sz {
                let target = lm_target_table(lm);
                let obj = LocalObj::get(arrow(&target), key_at(&links, t));
                let mut val = mixed_null();
                obj_get_any(&mut val, obj.ptr(), cc_col(this));
                if val.m_type != MT_NULL {
                    collection_get_any(ctrl, val, 0);
                }
            }
        } else {
            let r = ArrayPtr(this.add(CC_LEAF)).get(rd(index, IDX_ROW)) as u64;
            if r != 0 {
                collection_get_any(ctrl, Mixed { m_type: MT_DICTIONARY, _pad: 0, w: [r, 0] }, 0);
            }
        }
        if !idx_set_size(index, matches.len()) {
            vb_init(dest, true, 0);
            return;
        }
    }
    let m = &*(matches.begin.add(idx_next(index) * 24) as *const CxxVec<24>);
    let sz = m.len();
    vb_init(dest, rd::<u8>(this, CD_UNARY_KEYS) == 0 || sz == 0, sz);
    for i in 0..sz {
        vb_set_mixed(dest, i, m.begin.add(i * 24));
    }
}

// ---------------------------------------------------------------------------
// DictionarySize
// ---------------------------------------------------------------------------

/// `void DictionarySize::evaluate(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm14DictionarySize8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn dictionary_size_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let target = lm_target_table(cc_lm(this));
    let alloc = arrow(&target);
    let mut refs = local_value_int();
    refs.init();
    column_list_base_get_lists(this.add(CC_CLB), rd(index, IDX_ROW), refs.ptr());
    let rv = refs.vb();
    vb_init(dest, vb_from_list(rv), vb_size(rv));
    for i in 0..vb_size(rv) {
        let r = vb_get_int(rv, i) as usize;
        let s = get_collection_size_from_ref(r, alloc);
        vb_set_int(dest, i, s as i64);
    }
}
#[export_name = "_ZNK5realm14DictionarySize5cloneEv"]
pub unsafe extern "C-unwind" fn dictionary_size_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(CD_SIZE);
    cd_copy_construct(g.p, this, CollKind::DictionarySize);
    *ret = g.release();
    ret
}
#[export_name = "_ZN5realm14DictionarySizeD1Ev"]
pub unsafe extern "C-unwind" fn dictionary_size_d1(p: *mut u8) {
    cd_destroy(p, CollKind::Dictionary)
}
#[export_name = "_ZN5realm14DictionarySizeD0Ev"]
pub unsafe extern "C-unwind" fn dictionary_size_d0(p: *mut u8) {
    cd_destroy(p, CollKind::Dictionary);
    operator_delete(p, CD_SIZE);
}

// ---------------------------------------------------------------------------
// ColumnDictionaryKeys
// ---------------------------------------------------------------------------

#[inline]
unsafe fn dk_lm(this: *const u8) -> *mut u8 {
    this.add(DK_LM) as *mut u8
}
#[inline]
unsafe fn dk_links<'a>(this: *mut u8) -> &'a mut CxxVec<8> {
    &mut *(this.add(DK_LINKS) as *mut CxxVec<8>)
}

#[export_name = "_ZN5realm20ColumnDictionaryKeys11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn dictionary_keys_set_cluster(this: *mut u8, cluster: *const u8) {
    let lm = dk_lm(this);
    if lm_nb_hops(lm) > 0 {
        link_map_set_cluster(lm, cluster);
    } else {
        emplace_leaf_and_init(this.add(DK_LEAF), lm, cluster, rd(this, DK_COL));
    }
}
#[export_name = "_ZN5realm20ColumnDictionaryKeys14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn dictionary_keys_set_base_table(this: *mut u8, t: TableRef) {
    link_map_set_base_table(dk_lm(this), t)
}
#[export_name = "_ZNK5realm20ColumnDictionaryKeys14get_base_tableEv"]
pub unsafe extern "C-unwind" fn dictionary_keys_get_base_table(this: *const u8) -> TableRef {
    lm_base_table(dk_lm(this))
}
#[export_name = "_ZNK5realm20ColumnDictionaryKeys19get_comparison_typeEv"]
pub unsafe extern "C-unwind" fn dictionary_keys_get_comparison_type(this: *const u8) -> u16 {
    rd(this, DK_CMP)
}
#[export_name = "_ZNK5realm20ColumnDictionaryKeys20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn dictionary_keys_collect_dependencies(this: *const u8, tables: *mut CxxVec<4>) {
    link_map_collect_dependencies(dk_lm(this), tables)
}
/// `describe_expression_type(cmp) + describe_columns(lm, col) + ".@keys"`
#[export_name = "_ZNK5realm20ColumnDictionaryKeys11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
pub unsafe extern "C-unwind" fn dictionary_keys_description(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let mut s = LocalString::new();
    describe_type_and_columns(s.ptr(), state, rd(this, DK_CMP), dk_lm(this), rd(this, DK_COL));
    append_and_move(ret, &mut s, &[b".@keys"]);
    ret
}
/// `new ColumnDictionaryKeys(*this)`: key type, column, link map and
/// comparison type; no leaf, no links.
#[export_name = "_ZNK5realm20ColumnDictionaryKeys5cloneEv"]
pub unsafe extern "C-unwind" fn dictionary_keys_clone(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(DK_SIZE);
    let p = g.p;
    wr::<*const u8>(p, 0, dictionary_keys_vptr());
    wr::<i32>(p, DK_KEY_TYPE, rd(this, DK_KEY_TYPE));
    wr::<i64>(p, DK_COL, rd(this, DK_COL));
    link_map_copy_c1(dk_lm(p), dk_lm(this));
    wr::<u16>(p, DK_CMP, rd(this, DK_CMP));
    wr::<u8>(p, DK_LEAF_ENGAGED, 0);
    (p.add(DK_LINKS) as *mut CxxVec<8>).write(CxxVec::new());
    *ret = g.release();
    ret
}
unsafe fn dictionary_keys_destroy(this: *mut u8) {
    wr::<*const u8>(this, 0, dictionary_keys_vptr());
    dk_links(this).free_storage();
    leaf_reset(this.add(DK_LEAF));
    link_map_destroy(dk_lm(this));
}
#[export_name = "_ZN5realm20ColumnDictionaryKeysD1Ev"]
pub unsafe extern "C-unwind" fn dictionary_keys_d1(this: *mut u8) {
    dictionary_keys_destroy(this)
}
#[export_name = "_ZN5realm20ColumnDictionaryKeysD0Ev"]
pub unsafe extern "C-unwind" fn dictionary_keys_d0(this: *mut u8) {
    dictionary_keys_destroy(this);
    operator_delete(this, DK_SIZE);
}

/// A `BPlusTree<StringData>` local destroyed on scope exit.
#[repr(C, align(16))]
struct LocalStringTree([u8; L::BPlusTreeString_SIZE]);
struct StringTreeGuard(*mut u8);
impl Drop for StringTreeGuard {
    fn drop(&mut self) {
        unsafe { bptree_string_d1(self.0) }
    }
}

/// `keys.for_all(f)` / the `for_all_keys<StringData>` traversal: every key
/// of every leaf, in order, as `destination.set(n++, Mixed(key))`.
unsafe fn set_all_keys(keys: *const u8, dest: *mut u8) {
    #[repr(C)]
    struct Cap {
        dest: *mut u8,
        n: usize,
    }
    unsafe extern "C-unwind" fn cb(obj: *mut u8, node: *mut u8, _offset: usize) -> u32 {
        let c = &mut *(obj as *mut Cap);
        let leaf = node.add(L::BPlusTreeString_LeafNode_ARRAY_BASE);
        let sz = array_string_size(leaf);
        for i in 0..sz {
            let s = array_string_get(leaf, i);
            let m = if s.data.is_null() {
                mixed_null()
            } else {
                Mixed { m_type: MT_STRING, _pad: 0, w: [s.data as u64, s.size as u64] }
            };
            vb_set_value(c.dest, c.n, &m);
            c.n += 1;
        }
        tree::ADVANCE
    }
    let mut c = Cap { dest, n: 0 };
    tree::traverse(keys, (&raw mut c).cast(), cb as *const u8);
}

struct DictLocal([u64; L::Dictionary_SIZE / 8]);
struct DictGuard(*mut u8);
impl Drop for DictGuard {
    fn drop(&mut self) {
        unsafe { dictionary_d1(self.0) }
    }
}

/// `void ColumnDictionaryKeys::evaluate(Subexpr::Index&, ValueBase&)`
#[export_name = "_ZN5realm20ColumnDictionaryKeys8evaluateERNS_7Subexpr5IndexERNS_9ValueBaseE"]
pub unsafe extern "C-unwind" fn dictionary_keys_evaluate(this: *mut u8, index: *mut u8, dest: *mut u8) {
    let lm = dk_lm(this);
    if lm_nb_hops(lm) > 0 {
        if idx_initialize(index) {
            let links = dk_links(this);
            links.end = links.begin;
            // m_links = m_link_map.get_links(index): move assignment.
            let mut fresh = CxxVec::<8>::new();
            link_map_get_links(&mut fresh, lm, rd(index, IDX_ROW));
            links.free_storage();
            *links = fresh;
            if !idx_set_size(index, links.len()) {
                vb_init(dest, true, 0);
                return;
            }
        }
        let k: i64 = rd(dk_links(this).begin, idx_next(index) * 8);
        let target = lm_target_table(lm);
        let obj = LocalObj::get(arrow(&target), k);
        let mut d = DictLocal([0; L::Dictionary_SIZE / 8]);
        let dp = d.0.as_mut_ptr().cast::<u8>();
        obj_get_dictionary(dp, obj.ptr(), rd(this, DK_COL));
        let _g = DictGuard(dp);
        vb_init(dest, true, dictionary_size(dp));
        // dict.for_all_keys<StringData>(...)
        if dictionary_update_if_needed(dp) != 0 {
            let alloc: *const u8 = rd(dp, L::Dictionary_m_alloc);
            let top: *mut u8 = rd(dp, L::Dictionary_m_dictionary_top);
            let mut kt = LocalStringTree([0; L::BPlusTreeString_SIZE]);
            let keys = kt.0.as_mut_ptr();
            bptree_string_c1(keys, alloc);
            let _kg = StringTreeGuard(keys);
            bptree_init_from_ref(keys, ArrayPtr(top).get_as_ref(0));
            set_all_keys(keys, dest);
        }
    } else {
        let base = lm_base_table(lm);
        let alloc = arrow(&base);
        let leaf = ArrayPtr(this.add(DK_LEAF));
        let row: usize = rd(index, IDX_ROW);
        if leaf.get(row) != 0 {
            let mut top = crate::abi::array::stack_array(alloc);
            let tp = top.ptr();
            tp.set_parent(leaf.as_array_parent(), row);
            tp.init_from_parent();
            let mut kt = LocalStringTree([0; L::BPlusTreeString_SIZE]);
            let keys = kt.0.as_mut_ptr();
            bptree_string_c1(keys, alloc);
            let _kg = StringTreeGuard(keys);
            tree::set_parent(keys, tp.as_array_parent(), 0);
            tree::init_from_parent(keys);
            vb_init(dest, true, tree::size(keys));
            set_all_keys(keys, dest);
        }
    }
}

/// `ColumnDictionaryKeys Columns<Dictionary>::keys()`: the key type,
/// column, link map and comparison type of the dictionary column.
#[export_name = "_ZN5realm7ColumnsINS_10DictionaryEE4keysEv"]
pub unsafe extern "C-unwind" fn columns_dictionary_keys(ret: *mut u8, this: *const u8) -> *mut u8 {
    wr::<*const u8>(ret, 0, dictionary_keys_vptr());
    wr::<i32>(ret, DK_KEY_TYPE, rd(this, CD_KEY_TYPE));
    wr::<i64>(ret, DK_COL, cc_col(this));
    link_map_copy_c1(dk_lm(ret), cc_lm(this));
    wr::<u8>(ret, DK_LEAF_ENGAGED, 0);
    (ret.add(DK_LINKS) as *mut CxxVec<8>).write(CxxVec::new());
    wr::<u16>(ret, DK_CMP, rd(this, CC_CMP));
    ret
}
