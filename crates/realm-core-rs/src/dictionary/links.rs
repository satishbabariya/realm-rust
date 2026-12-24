//! Links: backlink maintenance (`clear_backlink`, `remove_backlinks`), link
//! removal (`nullify`, `replace_link`), `migrate()` from the legacy cluster
//! layout, `DictionaryLinkValues` and the `ObjCollectionBase<CollectionBase>`
//! members it inherits, and the `_Sp_counted_deleter` that owns a cloned
//! `DictionaryLinkValues`.

use super::nested::{
    ctor_parent, get_nested, lst_ctor_parent, lst_mixed_d1, lst_mixed_nullify, lst_mixed_remove_backlinks,
    lst_mixed_replace_link, LST_SIZE,
};
use super::*;
use crate::cxx::operator_delete;
use crate::db::SharedPtr;

// ---------------------------------------------------------------------------
// Backlinks
// ---------------------------------------------------------------------------

/// A nested `Dictionary` in a stack buffer, destroyed with the scope.
struct LocalDict([u64; SIZE / 8]);
impl LocalDict {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalDict {
    fn drop(&mut self) {
        unsafe { d2(self.ptr()) }
    }
}
/// A nested `Lst<Mixed>` in a stack buffer, destroyed with the scope.
struct LocalList([u64; LST_SIZE / 8]);
impl LocalList {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LocalList {
    fn drop(&mut self) {
        unsafe { lst_mixed_d1(self.ptr()) }
    }
}

/// `bool Dictionary::clear_backlink(size_t ndx, CascadeState&) const`
#[export_name = "_ZNK5realm10Dictionary14clear_backlinkEmRNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn clear_backlink(this: *mut u8, ndx: usize, state: *mut u8) -> bool {
    let value = tree::mixed_get(values(this), ndx);
    if m_is(&value, T_TYPED_LINK) {
        return remove_backlink(this, m_get_link(&value), state);
    }
    if m_is(&value, T_DICTIONARY) {
        let key = tree::mixed_get_key(values(this), ndx);
        let mut d = LocalDict([0; SIZE / 8]);
        ctor_parent(d.ptr(), this.add(CP), nested::stable_index(key));
        return remove_backlinks(d.ptr(), state);
    }
    if m_is(&value, T_LIST) {
        let key = tree::mixed_get_key(values(this), ndx);
        let mut l = LocalList([0; LST_SIZE / 8]);
        lst_ctor_parent(l.ptr(), this.add(CP), nested::stable_index(key));
        return lst_mixed_remove_backlinks(l.ptr(), state);
    }
    false
}

/// `bool Dictionary::remove_backlinks(CascadeState&) const`
#[export_name = "_ZNK5realm10Dictionary16remove_backlinksERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn remove_backlinks(this: *mut u8, state: *mut u8) -> bool {
    let sz = size(this);
    let mut recurse = false;
    for ndx in 0..sz {
        if clear_backlink(this, ndx, state) {
            recurse = true;
        }
    }
    recurse
}

/// `void Dictionary::nullify(size_t ndx)`
#[export_name = "_ZN5realm10Dictionary7nullifyEm"]
pub unsafe extern "C-unwind" fn nullify_ndx(this: *mut u8, ndx: usize) {
    let repl = get_replication(this);
    if !repl.is_null() {
        let key = do_get_key(this, ndx);
        repl_call4(repl, L::Replication_dictionary_set_VSLOT, this, ndx, key, NULL_MIXED);
    }
    tree::mixed_set(values(this), ndx, NULL_MIXED);
}

/// The nested-collection search shared by `nullify` and `replace_link`.
unsafe fn in_nested(this: *mut u8, mut f_dict: impl FnMut(*mut u8) -> bool, mut f_list: impl FnMut(*mut u8) -> bool) -> bool {
    let sz = size(this);
    for ndx in 0..sz {
        let val = tree::mixed_get(values(this), ndx);
        let key = do_get_key(this, ndx);
        if m_is(&val, T_DICTIONARY) {
            let d: SharedPtr = get_nested(this, &key, true);
            if f_dict(d.get()) {
                return true;
            }
        }
        if m_is(&val, T_LIST) {
            let l: SharedPtr = get_nested(this, &key, false);
            if f_list(l.get()) {
                return true;
            }
        }
    }
    false
}

/// `bool Dictionary::nullify(ObjLink target_link)`
#[export_name = "_ZN5realm10Dictionary7nullifyENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn nullify_link(this: *mut u8, target: ObjLink) -> bool {
    let ndx = find_first(this, m_link(target));
    if ndx != NPOS {
        nullify_ndx(this, ndx);
        return true;
    }
    in_nested(this, |d| nullify_link(d, target), |l| lst_mixed_nullify(l, target))
}

/// `bool Dictionary::replace_link(ObjLink old_link, ObjLink replace_link)`
#[export_name = "_ZN5realm10Dictionary12replace_linkENS_7ObjLinkES1_"]
pub unsafe extern "C-unwind" fn replace_link(this: *mut u8, old: ObjLink, new: ObjLink) -> bool {
    let ndx = find_first(this, m_link(old));
    if ndx != NPOS {
        let key = do_get_key(this, ndx);
        insert_impl(this, key, m_link(new));
        return true;
    }
    in_nested(this, |d| replace_link(d, old, new), |l| lst_mixed_replace_link(l, old, new))
}

/// `LinkCollectionPtr Dictionary::clone_as_obj_list() const`: a
/// `unique_ptr<ObjList>` (the `ObjList` base is at +8).
#[export_name = "_ZNK5realm10Dictionary17clone_as_obj_listEv"]
pub unsafe extern "C-unwind" fn clone_as_obj_list(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    if get_value_data_type(this) == T_LINK {
        let p = operator_new(DLV_SIZE);
        let g = FreeOnUnwind(p, DLV_SIZE);
        dlv_ctor_from_dictionary(p, this);
        core::mem::forget(g);
        *ret = p.add(DLV_OBJLIST);
    } else {
        *ret = core::ptr::null_mut();
    }
    ret
}

struct FreeOnUnwind(*mut u8, usize);
impl Drop for FreeOnUnwind {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, self.1) }
    }
}

// ---------------------------------------------------------------------------
// migrate()
// ---------------------------------------------------------------------------

/// `DictionaryClusterTree` (a local class): a `ClusterTree` plus `m_owner`.
const DCT_SIZE: usize = 0x38;
const DCT_OWNER: usize = 0x30;
const CT_TOP_POSITION: usize = 0x18;

extern "C" {
    fn realm_rs_dict_vt_cluster_tree() -> *const u8;
}

/// `DictionaryClusterTree::get_root_from_parent()`
pub(super) unsafe extern "C-unwind" fn dct_get_root_from_parent(ret: *mut *mut u8, this: *mut u8) -> *mut *mut u8 {
    crate::cluster_tree::tree_create_root_from_parent(ret, this, rd(this, DCT_OWNER), rd(this, CT_TOP_POSITION))
}
/// `~DictionaryClusterTree()` (D1 = D2)
pub(super) unsafe extern "C-unwind" fn dct_d1(this: *mut u8) {
    crate::cluster_tree::tree_d2(this)
}
/// `~DictionaryClusterTree()` (D0)
pub(super) unsafe extern "C-unwind" fn dct_d0(this: *mut u8) {
    crate::cluster_tree::tree_d2(this);
    operator_delete(this, DCT_SIZE);
}

/// `void Dictionary::migrate()`
#[export_name = "_ZN5realm10Dictionary7migrateEv"]
pub unsafe extern "C-unwind" fn migrate(this: *mut u8) {
    use crate::cluster::leaf::{Kind, LeafBuf};
    let dict_ref = base_get_collection_ref(this);
    if dict_ref == 0 {
        return;
    }
    let a = alloc(this);
    let mut ct = [0u64; DCT_SIZE / 8];
    let ctp = ct.as_mut_ptr().cast::<u8>();
    crate::cluster_tree::tree_c2(ctp, core::ptr::null_mut(), a, 0);
    wr(ctp, 0, realm_rs_dict_vt_cluster_tree().add(0x10));
    wr(ctp, DCT_OWNER, this.add(AP));
    struct CtGuard(*mut u8);
    impl Drop for CtGuard {
        fn drop(&mut self) {
            unsafe { crate::cluster_tree::tree_d2(self.0) }
        }
    }
    let ctg = CtGuard(ctp);
    if !crate::cluster_tree::tree_init_from_parent(ctp) {
        unreachable(1129);
    }
    // Create an empty dictionary in the old one's place
    base_set_collection_ref(this, 0);
    ensure_created(this);

    let mut kbuf = LeafBuf::new();
    let keys_leaf = kbuf.construct(Kind::String, a);
    let mut vbuf = LeafBuf::new();
    let vals_leaf = vbuf.construct(Kind::Mixed, a);
    // key_col: index 0, col_type_String; value_col: index 1, col_type_Mixed.
    const KEY_COL: i64 = (L::DataType_String as i64) << 16;
    const VALUE_COL: i64 = 1 | (6i64 << 16);
    struct St {
        this: *mut u8,
        keys: *mut u8,
        vals: *mut u8,
    }
    unsafe extern "C-unwind" fn each(obj: *mut u8, cluster: *const u8) -> i32 {
        let st = &*(obj as *const St);
        crate::cluster::cluster_init_leaf(cluster, KEY_COL, st.keys);
        crate::cluster::cluster_init_leaf(cluster, VALUE_COL, st.vals);
        let sz = crate::cluster::cluster_node_size(cluster);
        for i in 0..sz {
            let key = crate::array_string::get(st.keys, i);
            let (ndx, _actual) = find_impl_raw(st.this, m_string(key));
            tree::string_insert(keys(st.this), ndx, key);
            let mut v = NULL_MIXED;
            crate::array_mixed::get(&mut v, st.vals, i);
            tree::mixed_insert(values(st.this), ndx, v);
        }
        0 // IteratorControl::AdvanceToNext
    }
    let mut st = St { this, keys: keys_leaf.p, vals: vals_leaf.p };
    crate::cluster_tree::tree_traverse(ctp, (&mut st as *mut St).cast(), each as *const ());
    crate::abi::array::destroy_deep_ref(dict_ref, a);
    drop(vbuf);
    drop(kbuf);
    drop(ctg);
}

// ---------------------------------------------------------------------------
// DictionaryLinkValues
// ---------------------------------------------------------------------------

pub(super) const DLV_SIZE: usize = L::DictionaryLinkValues_SIZE;
const DLV_OBJLIST: usize = L::DictionaryLinkValues_OBJLIST_BASE;
const DLV_UNRESOLVED: usize = L::DictionaryLinkValues_m_unresolved;
const DLV_SOURCE: usize = L::DictionaryLinkValues_m_source;
const _: () = assert!(DLV_SIZE == 288 && DLV_OBJLIST == 8 && DLV_UNRESOLVED == 16 && DLV_SOURCE == 40);
const _: () = assert!(DLV_SOURCE + SIZE == DLV_SIZE);

#[inline]
unsafe fn src(this: *const u8) -> *mut u8 {
    (this as *mut u8).add(DLV_SOURCE)
}

unsafe fn dlv_bases(p: *mut u8) {
    let vt = rtti::dlv_vtable();
    wr(p, 0, vt.add(0x10));
    wr(p, DLV_OBJLIST, vt.add(0x188));
    core::ptr::write_bytes(p.add(DLV_UNRESOLVED), 0, 24);
}

/// `DictionaryLinkValues(const Dictionary& source)` at `p`.
pub(crate) unsafe fn dlv_ctor_from_dictionary(p: *mut u8, source: *const u8) {
    dlv_bases(p);
    copy_construct(src(p), source);
}

#[export_name = "_ZN5realm20DictionaryLinkValuesC2ERKNS_10DictionaryE"]
pub unsafe extern "C-unwind" fn dlv_c2_dict(p: *mut u8, source: *const u8) {
    dlv_ctor_from_dictionary(p, source)
}
#[export_name = "_ZN5realm20DictionaryLinkValuesC1ERKNS_10DictionaryE"]
pub unsafe extern "C-unwind" fn dlv_c1_dict(p: *mut u8, source: *const u8) {
    dlv_ctor_from_dictionary(p, source)
}

/// `DictionaryLinkValues(const Obj& obj, ColKey col_key)`: `m_source(obj, col_key)`.
#[export_name = "_ZN5realm20DictionaryLinkValuesC2ERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn dlv_c2_obj(p: *mut u8, obj: *const u8, ck: i64) {
    dlv_bases(p);
    let s = src(p);
    ctor_colkey(s, ck, 1);
    let g = PartialDict(s);
    set_owner_obj(s, obj, ck);
    core::mem::forget(g);
}
#[export_name = "_ZN5realm20DictionaryLinkValuesC1ERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn dlv_c1_obj(p: *mut u8, obj: *const u8, ck: i64) {
    dlv_c2_obj(p, obj, ck)
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm7ObjListD2Ev"]
    fn obj_list_d2(p: *mut u8);
}

/// `~DictionaryLinkValues()` (D2 = D1)
#[export_name = "_ZN5realm20DictionaryLinkValuesD2Ev"]
pub unsafe extern "C-unwind" fn dlv_d2(p: *mut u8) {
    let vt = rtti::dlv_vtable();
    wr(p, 0, vt.add(0x10));
    wr(p, DLV_OBJLIST, vt.add(0x188));
    d2(src(p));
    let ocb = rtti::ocb_vtable();
    wr(p, 0, ocb.add(0x10));
    wr(p, DLV_OBJLIST, ocb.add(0x170));
    let b: *mut u8 = rd(p, DLV_UNRESOLVED);
    if !b.is_null() {
        operator_delete(b, rd::<usize>(p, DLV_UNRESOLVED + 16) - b as usize);
    }
    obj_list_d2(p.add(DLV_OBJLIST));
    wr(p, 0, nested::vt_collection_base().add(0x10));
    crate::collection::collection_d2(p);
}
#[export_name = "_ZN5realm20DictionaryLinkValuesD1Ev"]
pub unsafe extern "C-unwind" fn dlv_d1(p: *mut u8) {
    dlv_d2(p)
}
#[export_name = "_ZN5realm20DictionaryLinkValuesD0Ev"]
pub unsafe extern "C-unwind" fn dlv_d0(p: *mut u8) {
    dlv_d2(p);
    operator_delete(p, DLV_SIZE);
}

#[export_name = "_ZNK5realm20DictionaryLinkValues4sizeEv"]
pub unsafe extern "C-unwind" fn dlv_size(p: *const u8) -> usize {
    size(src(p))
}
#[export_name = "_ZNK5realm20DictionaryLinkValues7is_nullEm"]
pub unsafe extern "C-unwind" fn dlv_is_null(p: *const u8, ndx: usize) -> bool {
    is_null(src(p), ndx)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues7get_anyEm"]
pub unsafe extern "C-unwind" fn dlv_get_any(ret: *mut Mixed, p: *const u8, ndx: usize) -> *mut Mixed {
    get_any(ret, src(p), ndx)
}
#[export_name = "_ZN5realm20DictionaryLinkValues5clearEv"]
pub unsafe extern "C-unwind" fn dlv_clear(p: *mut u8) {
    clear(src(p))
}
#[export_name = "_ZNK5realm20DictionaryLinkValues3minEPm"]
pub unsafe extern "C-unwind" fn dlv_min(ret: *mut OptMixed, p: *const u8, n: *mut usize) -> *mut OptMixed {
    agg::min(ret, src(p), n)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues3maxEPm"]
pub unsafe extern "C-unwind" fn dlv_max(ret: *mut OptMixed, p: *const u8, n: *mut usize) -> *mut OptMixed {
    agg::max(ret, src(p), n)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues3sumEPm"]
pub unsafe extern "C-unwind" fn dlv_sum(ret: *mut OptMixed, p: *const u8, n: *mut usize) -> *mut OptMixed {
    agg::sum(ret, src(p), n)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues3avgEPm"]
pub unsafe extern "C-unwind" fn dlv_avg(ret: *mut OptMixed, p: *const u8, n: *mut usize) -> *mut OptMixed {
    agg::avg(ret, src(p), n)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues4sortERSt6vectorImSaImEEb"]
pub unsafe extern "C-unwind" fn dlv_sort(p: *const u8, indices: *mut u8, ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    agg::sort(src(p), indices, (ascending) as u32)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues8distinctERSt6vectorImSaImEESt8optionalIbE"]
pub unsafe extern "C-unwind" fn dlv_distinct(p: *const u8, indices: *mut u8, order: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let order: u16 = order as u16;
    agg::distinct(src(p), indices, order.into())
}
#[export_name = "_ZNK5realm20DictionaryLinkValues8find_anyENS_5MixedE"]
pub unsafe extern "C-unwind" fn dlv_find_any(p: *const u8, value: Mixed) -> usize {
    find_any(src(p), value)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues7get_objEv"]
pub unsafe extern "C" fn dlv_get_obj(p: *const u8) -> *const u8 {
    src(p).add(OBJ)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues11get_col_keyEv"]
pub unsafe extern "C" fn dlv_get_col_key(p: *const u8) -> i64 {
    col_key(src(p))
}
/// `m_source.has_changed()`: the inline `CollectionBaseImpl::has_changed`,
/// through the source's vtable.
#[export_name = "_ZNK5realm20DictionaryLinkValues11has_changedEv"]
pub unsafe extern "C-unwind" fn dlv_has_changed(p: *const u8) -> bool {
    let s = src(p);
    let f: unsafe extern "C-unwind" fn(*const u8) -> bool = core::mem::transmute(vfn(s, L::CollectionBase_has_changed_VSLOT));
    f(s)
}
#[export_name = "_ZNK5realm20DictionaryLinkValues19get_collection_typeEv"]
pub extern "C" fn dlv_get_collection_type(_p: *const u8) -> u32 {
    L::CollectionType_List
}
#[export_name = "_ZNK5realm20DictionaryLinkValues19do_update_if_neededEv"]
pub unsafe extern "C-unwind" fn dlv_do_update_if_needed(p: *const u8) -> i32 {
    update_if_needed(src(p))
}
#[export_name = "_ZNK5realm20DictionaryLinkValues16get_mutable_treeEv"]
pub extern "C" fn dlv_get_mutable_tree(_p: *const u8) -> *mut u8 {
    core::ptr::null_mut()
}
#[export_name = "_ZN5realm20DictionaryLinkValues9set_ownerERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn dlv_set_owner_obj(p: *mut u8, obj: *const u8, ck: i64) {
    set_owner_obj(src(p), obj, ck)
}
#[export_name = "_ZN5realm20DictionaryLinkValues9set_ownerESt10shared_ptrINS_16CollectionParentEENS_11StableIndexE"]
pub unsafe extern "C-unwind" fn dlv_set_owner_parent(p: *mut u8, parent: *mut [*mut u8; 2], index: u64) {
    // `m_source.set_owner(std::move(parent), index)`: a moved temporary.
    let mut tmp = [(*parent)[0], (*parent)[1]];
    *parent = [core::ptr::null_mut(); 2];
    struct Rel<'a>(&'a mut [*mut u8; 2]);
    impl Drop for Rel<'_> {
        fn drop(&mut self) {
            if !self.0[1].is_null() {
                unsafe { sp_release(self.0[1]) }
            }
        }
    }
    let r = Rel(&mut tmp);
    set_owner_parent(src(p), r.0, index);
}
#[export_name = "_ZNK5realm20DictionaryLinkValues8get_pathEv"]
pub unsafe extern "C-unwind" fn dlv_get_path(ret: *mut u8, p: *const u8) -> *mut u8 {
    nested::get_path(ret, src(p))
}
#[export_name = "_ZNK5realm20DictionaryLinkValues14get_short_pathEv"]
pub unsafe extern "C-unwind" fn dlv_get_short_path(ret: *mut u8, p: *const u8) -> *mut u8 {
    nested::get_short_path(ret, src(p))
}
#[export_name = "_ZNK5realm20DictionaryLinkValues15get_stable_pathEv"]
pub unsafe extern "C-unwind" fn dlv_get_stable_path(ret: *mut u8, p: *const u8) -> *mut u8 {
    nested::get_stable_path(ret, src(p))
}

/// `ObjKey DictionaryLinkValues::get_key(size_t ndx) const`
#[export_name = "_ZNK5realm20DictionaryLinkValues7get_keyEm"]
pub unsafe extern "C-unwind" fn dlv_get_key(p: *const u8, ndx: usize) -> i64 {
    let mut val = NULL_MIXED;
    get_any(&mut val, src(p), ndx);
    if m_is(&val, T_LINK) || m_is(&val, T_TYPED_LINK) {
        return m_objkey(&val);
    }
    -1
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm5Group10get_objectENS_7ObjLinkE"]
    fn group_get_object(ret: *mut u8, g: *mut u8, link: ObjLink) -> *mut u8;
}

/// `Obj DictionaryLinkValues::get_object(size_t row_ndx) const`
#[export_name = "_ZNK5realm20DictionaryLinkValues10get_objectEm"]
pub unsafe extern "C-unwind" fn dlv_get_object(ret: *mut u8, p: *const u8, ndx: usize) -> *mut u8 {
    let mut val = NULL_MIXED;
    get_any(&mut val, src(p), ndx);
    if m_is(&val, T_TYPED_LINK) {
        // get_table() = get_obj().get_table()
        let tr: TableRef = rd(dlv_get_obj(p), L::Obj_m_table);
        let t = table_ref_arrow(&tr);
        group_get_object(ret, table_get_parent_group(t), m_get_link(&val));
        return ret;
    }
    obj_default(ret);
    ret
}

/// `std::make_unique<DictionaryLinkValues>(m_source)`
unsafe fn dlv_clone(p: *const u8) -> *mut u8 {
    let n = operator_new(DLV_SIZE);
    let g = FreeOnUnwind(n, DLV_SIZE);
    dlv_ctor_from_dictionary(n, src(p));
    core::mem::forget(g);
    n
}

/// `LinkCollectionPtr DictionaryLinkValues::clone_obj_list() const`
#[export_name = "_ZNK5realm20DictionaryLinkValues14clone_obj_listEv"]
pub unsafe extern "C-unwind" fn dlv_clone_obj_list(ret: *mut *mut u8, p: *const u8) -> *mut *mut u8 {
    *ret = dlv_clone(p).add(DLV_OBJLIST);
    ret
}

/// `CollectionBasePtr DictionaryLinkValues::clone_collection() const`: the
/// `unique_ptr` converted to a `shared_ptr` (`_Sp_counted_deleter`).
#[export_name = "_ZNK5realm20DictionaryLinkValues16clone_collectionEv"]
pub unsafe extern "C-unwind" fn dlv_clone_collection(ret: *mut [*mut u8; 2], p: *const u8) -> *mut [*mut u8; 2] {
    let n = dlv_clone(p);
    (*ret)[0] = n;
    (*ret)[1] = core::ptr::null_mut();
    struct DelDlv(*mut u8);
    impl Drop for DelDlv {
        fn drop(&mut self) {
            unsafe { dlv_d0(self.0) }
        }
    }
    let g = DelDlv(n);
    let cb = operator_new(24);
    core::mem::forget(g);
    wr(cb, 0, rtti::sp_deleter_dlv_vtable().add(0x10));
    wr::<u64>(cb, 8, 0x0000_0001_0000_0001);
    wr(cb, 16, n);
    (*ret)[1] = cb;
    ret
}

// --- ObjCollectionBase<CollectionBase> --------------------------------------

unsafe fn vcall<R>(p: *const u8, slot: usize) -> R {
    let f: unsafe extern "C-unwind" fn(*const u8) -> R = core::mem::transmute(vfn(p, slot));
    f(p)
}

/// `void get_dependencies(TableVersions&) const`
// Protected `ObjCollectionBase` virtuals the layout probe cannot name; byte
// offsets read from the oracle's DictionaryLinkValues vtable (minus the
// 16-byte offset-to-top/typeinfo header).
const OCB_DO_UPDATE_IF_NEEDED_VSLOT: usize = 0x128;
const OCB_GET_MUTABLE_TREE_VSLOT: usize = 0x130;
const OCB_CLONE_OBJ_LIST_VSLOT: usize = 0x160;

#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE16get_dependenciesERNS_13TableVersionsE"]
pub unsafe extern "C-unwind" fn ocb_get_dependencies(p: *const u8, versions: *mut u8) {
    if !vcall::<bool>(p, L::CollectionBase_is_attached_VSLOT) {
        return;
    }
    let obj: *const u8 = vcall(p, L::CollectionBase_get_obj_VSLOT);
    let tr: TableRef = rd(obj, L::Obj_m_table);
    let t = crate::table_ref::const_table_ref_arrow((&raw const tr).cast());
    let version = alloc_content_version(t);
    let t = crate::table_ref::const_table_ref_arrow((&raw const tr).cast());
    let key: u32 = rd(t, L::Table_m_key);
    // versions.emplace_back(key, version): 16-byte elements.
    let end: *mut u8 = rd(versions, 8);
    let cap: *mut u8 = rd(versions, 16);
    if end != cap {
        wr::<u64>(end, 0, key as u64);
        wr::<u64>(end, 8, version);
        wr(versions, 8, end.add(16));
        return;
    }
    let begin: *mut u8 = rd(versions, 0);
    let n = (end as usize - begin as usize) / 16;
    const MAX: usize = isize::MAX as usize / 16;
    if n == MAX {
        crate::table_view::throw_length_error(b"vector::_M_realloc_insert\0");
    }
    let mut len = n + core::cmp::max(n, 1);
    if len > MAX {
        len = MAX;
    }
    let nb = operator_new(len * 16);
    wr::<u32>(nb, n * 16, key);
    wr::<u64>(nb, n * 16 + 8, version);
    if n > 0 {
        core::ptr::copy_nonoverlapping(begin, nb, n * 16);
    }
    if !begin.is_null() {
        operator_delete(begin, cap as usize - begin as usize);
    }
    wr(versions, 0, nb);
    wr(versions, 8, nb.add((n + 1) * 16));
    wr(versions, 16, nb.add(len * 16));
}

/// `update_if_needed()`: `do_update_if_needed()` then `update_unresolved`.
unsafe fn ocb_update_if_needed(p: *const u8) -> i32 {
    let status: i32 = vcall(p, OCB_DO_UPDATE_IF_NEEDED_VSLOT);
    match status {
        DETACHED => {
            let b: *mut u8 = rd(p, DLV_UNRESOLVED);
            wr(p as *mut u8, DLV_UNRESOLVED + 8, b);
        }
        UPDATED => {
            let tree: *const u8 = vcall(p, OCB_GET_MUTABLE_TREE_VSLOT);
            crate::collection::update_unresolved((p as *mut u8).add(DLV_UNRESOLVED), tree);
        }
        _ => {}
    }
    status
}

#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE14sync_if_neededEv"]
pub unsafe extern "C-unwind" fn ocb_sync_if_needed(p: *const u8) {
    ocb_update_if_needed(p);
}
#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE10is_in_syncEv"]
pub extern "C" fn ocb_is_in_sync(_p: *const u8) -> bool {
    true
}
#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE17clone_as_obj_listEv"]
pub unsafe extern "C-unwind" fn ocb_clone_as_obj_list(ret: *mut *mut u8, p: *const u8) -> *mut *mut u8 {
    let f: unsafe extern "C-unwind" fn(*mut *mut u8, *const u8) -> *mut *mut u8 =
        core::mem::transmute(vfn(p, OCB_CLONE_OBJ_LIST_VSLOT));
    f(ret, p)
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
    fn obj_get_target_table(obj: *const u8, col: i64) -> TableRef;
}

/// `TableRef get_target_table() const` = `get_obj().get_target_table(get_col_key())`
#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE16get_target_tableEv"]
pub unsafe extern "C-unwind" fn ocb_get_target_table(p: *const u8) -> TableRef {
    let obj: *const u8 = vcall(p, L::CollectionBase_get_obj_VSLOT);
    let ck: i64 = vcall(p, L::CollectionBase_get_col_key_VSLOT);
    obj_get_target_table(obj, ck)
}

/// `bool matches(const ObjList& other) const`
#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE7matchesERKNS_7ObjListE"]
pub unsafe extern "C-unwind" fn ocb_matches(p: *const u8, other: *const u8) -> bool {
    let mut o = [0u64; 8];
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) -> *mut u8 =
        core::mem::transmute(vfn(other, L::ObjList_get_owning_obj_VSLOT));
    f(o.as_mut_ptr().cast(), other);
    let other_key = o[2] as i64;
    let obj: *const u8 = vcall(p, L::CollectionBase_get_obj_VSLOT);
    if rd::<i64>(obj, L::Obj_m_key) != other_key {
        return false;
    }
    let other_ck: i64 = vcall(other, L::ObjList_get_owning_col_key_VSLOT);
    let ck: i64 = vcall(p, L::CollectionBase_get_col_key_VSLOT);
    ck == other_ck
}

/// `Obj get_owning_obj() const` = `get_obj()`
#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE14get_owning_objEv"]
pub unsafe extern "C-unwind" fn ocb_get_owning_obj(ret: *mut u8, p: *const u8) -> *mut u8 {
    let obj: *const u8 = vcall(p, L::CollectionBase_get_obj_VSLOT);
    core::ptr::copy_nonoverlapping(obj, ret, L::Obj_SIZE);
    ret
}

/// `ColKey get_owning_col_key() const` = `get_col_key()`
#[export_name = "_ZNK5realm17ObjCollectionBaseINS_14CollectionBaseEE18get_owning_col_keyEv"]
pub unsafe extern "C-unwind" fn ocb_get_owning_col_key(p: *const u8) -> i64 {
    vcall(p, L::CollectionBase_get_col_key_VSLOT)
}

// --- _Sp_counted_deleter<DictionaryLinkValues*, default_delete<...>> --------

#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn spd_d2(_p: *mut u8) {}
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn spd_d1(_p: *mut u8) {}
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn spd_d0(p: *mut u8) {
    operator_delete(p, 24)
}
/// `_M_dispose()`: `delete m_ptr` (the virtual deleting destructor).
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn spd_dispose(p: *mut u8) {
    let o: *mut u8 = rd(p, 16);
    if !o.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(o, 8));
        f(o);
    }
}
/// `_M_destroy()`: `delete this`.
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn spd_destroy(p: *mut u8) {
    operator_delete(p, 24)
}

extern "C" {
    fn strcmp(a: *const u8, b: *const u8) -> i32;
}

/// `_M_get_deleter(const type_info& ti)`: the deleter (at +16) when `ti` is
/// `typeid(default_delete<DictionaryLinkValues>)`. `type_info::operator==`
/// compares the names (by address, else by `strcmp` unless the name starts
/// with '*').
#[export_name = "_ZNSt19_Sp_counted_deleterIPN5realm20DictionaryLinkValuesESt14default_deleteIS1_ESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn spd_get_deleter(p: *mut u8, ti: *const u8) -> *mut u8 {
    let mine = rtti::default_delete_dlv_name();
    let name: *const u8 = rd(ti, 8);
    if name == mine || (*name != b'*' && strcmp(name, mine) == 0) {
        p.add(16)
    } else {
        core::ptr::null_mut()
    }
}
