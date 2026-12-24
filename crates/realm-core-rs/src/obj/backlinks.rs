//! Backlink maintenance and the link-rewriting `LinkTranslator` subclasses:
//! `nullify_link` (`LinkNullifier`), `assign_pk_and_backlinks`
//! (`LinkReplacer`), `handle_multiple_backlinks_during_schema_migration`
//! (`EmbeddedObjectLinkMigrator`).

use super::collections::{vfn, DictionaryBuf, Guard, LstMixedBuf, SetBuf};
use super::rtti::Slot;
use super::*;
use crate::cluster::leaf::Leaf;
use crate::link_translator as lt;

// Replication vtable slots.
const R_SET_ERASE: usize = 0x88;
const R_NULLIFY_LINK: usize = 0xd8;
const R_LINK_LIST_NULLIFY: usize = 0xe0;

/// `Lst<ObjKey>`: 0xc0 bytes; its `BPlusTree<ObjKey>*` at +0xb8.
const LST_OBJKEY_SIZE: usize = 0xc0;
const LST_TREE: usize = 0xb8;
const _: () = assert!(LST_OBJKEY_SIZE + 0x28 == L::LnkLst_SIZE);
/// `Set<T>::m_tree` (`std::unique_ptr<BPlusTreeBase>`)
const SET_TREE: usize = 0x08;
/// `LnkLst::m_list` and its unresolved-index vector.
const LL_LIST: usize = 0x28;
const LL_UNRESOLVED: usize = 0x10;
/// `BPlusTree::erase(size_t)` (vslot 2)
const BPT_ERASE: usize = 0x10;

/// `std::pair<size_t, bool>` (rax:rdx).
#[repr(C)]
pub(crate) struct Pair(usize, bool);
const _: () = assert!(core::mem::size_of::<Pair>() == 16);

/// `Set<Mixed>::iterator` as `find_impl` returns it.
#[repr(C)]
struct SetIter {
    val: Mixed,
    list: *const u8,
    ndx: usize,
}
const _: () = assert!(core::mem::size_of::<SetIter>() == 0x28);

/// `size_t Set<Mixed>::find(Mixed value) const` (set.hpp template; obj.o is
/// its only archive definer): `find_impl`, then `it != end() && *it == value`.
#[export_name = "_ZNK5realm3SetINS_5MixedEE4findES1_"]
pub unsafe extern "C-unwind" fn set_mixed_find(this: *const u8, value: Mixed) -> usize {
    let mut it = core::mem::MaybeUninit::<SetIter>::uninit();
    set_mixed_find_impl(it.as_mut_ptr(), this, &value);
    let it = it.assume_init();
    let end = if crate::set::set_mixed_update_if_needed(this) != L::UpdateStatus_Detached {
        crate::set::tree_size(crate::set::m_tree(this))
    } else {
        0
    };
    if it.ndx == end {
        return usize::MAX;
    }
    // same 24-byte repr(C) layout
    let v: Mixed = core::mem::transmute(crate::set::set_mixed_get(it.list, it.ndx));
    if crate::mixed::compare(&v, &value) == 0 {
        it.ndx
    } else {
        usize::MAX
    }
}

// ABI-identical redeclarations of symbols other modules declare with other
// pointee types.
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm3LstINS_6ObjKeyEE10find_firstERKS1_"]
    fn lst_objkey_find_first(this: *const u8, key: *const i64) -> usize;
    #[link_name = "_ZN5realm3LstINS_6ObjKeyEE3setEmS1_"]
    fn lst_objkey_set(this: *mut u8, ndx: usize, key: i64) -> i64;
    #[link_name = "_ZNK5realm6LnkLst10find_firstERKNS_6ObjKeyE"]
    fn lnklst_find_first(this: *const u8, key: *const i64) -> usize;
    #[link_name = "_ZN5realm6LnkLst12replace_linkENS_6ObjKeyES1_"]
    fn lnklst_replace_link(this: *mut u8, old: i64, new: i64);
    #[link_name = "_ZN5realm5_impl12virtual2realERKSt6vectorImSaImEEm"]
    fn virtual2real(v: *const u8, ndx: usize) -> usize;
    #[link_name = "_ZNK5realm3SetINS_6ObjKeyEE4findES1_"]
    fn set_objkey_find(this: *const u8, key: i64) -> usize;
    #[link_name = "_ZN5realm3SetINS_6ObjKeyEE5eraseES1_"]
    fn set_objkey_erase(this: *mut u8, key: i64) -> Pair;
    #[link_name = "_ZN5realm3SetINS_6ObjKeyEE6insertES1_"]
    fn set_objkey_insert(this: *mut u8, key: i64) -> Pair;
    #[link_name = "_ZNK5realm3SetINS_5MixedEE9find_implERKS1_"]
    fn set_mixed_find_impl(ret: *mut SetIter, this: *const u8, v: *const Mixed) -> *mut SetIter;
    #[link_name = "_ZN5realm3SetINS_5MixedEE5eraseES1_"]
    fn set_mixed_erase(this: *mut u8, v: Mixed) -> Pair;
    #[link_name = "_ZN5realm3SetINS_5MixedEE6insertES1_"]
    fn set_mixed_insert(this: *mut u8, v: Mixed) -> Pair;
    #[link_name = "_ZN5realm3LstINS_5MixedEE7nullifyENS_7ObjLinkE"]
    fn lst_mixed_nullify(this: *mut u8, key: i64, table: u64) -> bool;
    #[link_name = "_ZN5realm3LstINS_5MixedEE12replace_linkENS_7ObjLinkES3_"]
    fn lst_mixed_replace_link(this: *mut u8, ok: i64, ot: u64, nk: i64, nt: u64) -> bool;
    #[link_name = "_ZNK5realm3LstINS_5MixedEE10find_firstERKS1_"]
    fn lst_mixed_find_first(this: *const u8, v: *const Mixed) -> usize;
    #[link_name = "_ZN5realm3LstINS_5MixedEE6insertEmS1_"]
    fn lst_mixed_insert(this: *mut u8, ndx: usize, v: Mixed);
    #[link_name = "_ZN5realm10Dictionary7nullifyENS_7ObjLinkE"]
    fn dictionary_nullify(this: *mut u8, key: i64, table: u64) -> bool;
    #[link_name = "_ZN5realm10Dictionary12replace_linkENS_7ObjLinkES1_"]
    fn dictionary_replace_link(this: *mut u8, ok: i64, ot: u64, nk: i64, nt: u64) -> bool;
    #[link_name = "_ZNK5realm10Dictionary8find_anyENS_5MixedE"]
    fn dictionary_find_any(this: *const u8, v: Mixed) -> usize;
    #[link_name = "_ZNK5realm10Dictionary7get_keyEm"]
    fn dictionary_get_key(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed;
    #[link_name = "_ZN5realm10Dictionary6insertENS_5MixedES1_"]
    fn dictionary_insert(ret: *mut u8, this: *mut u8, key: Mixed, value: Mixed) -> *mut u8;
    #[link_name = "_ZNK5realm14CollectionBase17get_property_nameEv"]
    fn collection_base_get_property_name(this: *const u8) -> StringData;
    #[link_name = "_ZN5realm10converters23EmbeddedObjectConverter5trackERKNS_3ObjES4_"]
    fn eoc_track(this: *mut u8, src: *const Obj, dst: *const Obj);
    #[link_name = "_ZN5realm10converters23EmbeddedObjectConverter15process_pendingEv"]
    fn eoc_process_pending(this: *mut u8);
    #[link_name = "_ZN5realm9TableView7do_syncEv"]
    fn table_view_do_sync(this: *mut u8);
    #[link_name = "_ZN5realm9TableViewD1Ev"]
    fn table_view_d1(this: *mut u8);
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn allocator_get_content_version(alloc: *mut u8) -> u64;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn tref_deref(t: *const TRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_tref_arrow(t: *const TRef) -> *mut u8;
}
extern "C" {
    #[link_name = "_ZTVN5realm9TableViewE"]
    static TABLE_VIEW_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static DESCRIPTOR_ORDERING_VTABLE: [*const u8; 0];
}


/// The column's leaf attached to the object's row through a plain
/// `Array fields(alloc); fields.init_from_mem(m_mem);` (read-only paths).
unsafe fn backlinks_at(fields: &mut crate::abi::array::StackArray, buf: &mut LeafBuf, o: *const Obj, col: i64) -> Leaf {
    let alloc = get_alloc(o);
    *fields = crate::abi::array::stack_array(alloc);
    let f = fields.ptr();
    f.init_from_mem((*o).mem());
    let leaf = buf.construct(Kind::Backlink, alloc);
    leaf.set_parent(f.0.add(L::Array_ARRAYPARENT_BASE), col_idx(col) as usize + 1);
    leaf.init_from_parent();
    leaf
}

/// `size_t Obj::get_backlink_cnt(ColKey) const`
#[export_name = "_ZNK5realm3Obj16get_backlink_cntENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_backlink_cnt(this: *const Obj, col: i64) -> usize {
    let mut fields = crate::abi::array::stack_array(core::ptr::null());
    let mut buf = LeafBuf::new();
    let leaf = backlinks_at(&mut fields, &mut buf, this, col);
    crate::array_backlink::get_backlink_count(leaf.p, (*this).row)
}

/// `ObjKey Obj::get_backlink(ColKey backlink_col, size_t backlink_ndx) const`
#[export_name = "_ZNK5realm3Obj12get_backlinkENS_6ColKeyEm"]
pub unsafe extern "C-unwind" fn get_backlink(this: *const Obj, col: i64, ndx: usize) -> i64 {
    table_check_column(get_table_arrow(this), col);
    let mut fields = crate::abi::array::stack_array(core::ptr::null());
    let mut buf = LeafBuf::new();
    let leaf = backlinks_at(&mut fields, &mut buf, this, col);
    crate::array_backlink::get_backlink(leaf.p, (*this).row, ndx)
}

/// The backlink column for `origin_col_key` of `origin`.
unsafe fn backlink_col_of(this: *const Obj, origin: *const u8, origin_col: i64) -> i64 {
    let t = col_type(origin_col);
    if t == CT_TYPEDLINK || t == CT_MIXED || col_has(origin_col, ATTR_DICTIONARY) {
        table_find_backlink_column(get_table_arrow(this), origin_col, table_key(origin))
    } else {
        table_get_opposite_column(origin, origin_col)
    }
}

/// `ObjKey Obj::get_backlink(const Table&, ColKey, size_t) const`
#[export_name = "_ZNK5realm3Obj12get_backlinkERKNS_5TableENS_6ColKeyEm"]
pub unsafe extern "C-unwind" fn get_backlink_origin(this: *const Obj, origin: *const u8, origin_col: i64, ndx: usize) -> i64 {
    let bl = backlink_col_of(this, origin, origin_col);
    get_backlink(this, bl, ndx)
}

/// `size_t Obj::get_backlink_count() const`
#[export_name = "_ZNK5realm3Obj18get_backlink_countEv"]
pub unsafe extern "C-unwind" fn get_backlink_count(this: *const Obj) -> usize {
    checked_update_if_needed(this);
    let mut cnt = 0usize;
    for_each_backlink_column(tarrow(this), |bl| {
        cnt += get_backlink_cnt(this, bl);
        false
    });
    cnt
}

/// `size_t Obj::get_backlink_count(const Table& origin, ColKey origin_col_key) const`
#[export_name = "_ZNK5realm3Obj18get_backlink_countERKNS_5TableENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_backlink_count_origin(this: *const Obj, origin: *const u8, origin_col: i64) -> usize {
    checked_update_if_needed(this);
    let tk = table_key(origin);
    if tk == TABLE_KEY_NULL {
        return 0;
    }
    let t = col_type(origin_col);
    let bl = if t == CT_TYPEDLINK || t == CT_MIXED || col_has(origin_col, ATTR_DICTIONARY) {
        table_find_backlink_column(get_table_arrow(this), origin_col, tk)
    } else {
        table_get_opposite_column(origin, origin_col)
    };
    get_backlink_cnt(this, bl)
}

/// `std::vector<ObjKey> Obj::get_all_backlinks(ColKey) const`
#[export_name = "_ZNK5realm3Obj17get_all_backlinksENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_all_backlinks(ret: *mut [*mut i64; 3], this: *const Obj, col: i64) -> *mut [*mut i64; 3] {
    checked_update_if_needed(this);
    table_check_column(get_table_arrow(this), col);
    let mut fields = crate::abi::array::stack_array(core::ptr::null());
    let mut buf = LeafBuf::new();
    let leaf = backlinks_at(&mut fields, &mut buf, this, col);
    let row = (*this).row;
    let cnt = crate::array_backlink::get_backlink_count(leaf.p, row);
    *ret = [core::ptr::null_mut(); 3];
    // vec.reserve(cnt)
    if cnt > (isize::MAX as usize) / 8 {
        crate::query_engine::throw_length_error(b"vector::reserve\0".as_ptr());
    }
    let g = Guard(Some(move || {
        let b = (*ret)[0];
        if !b.is_null() {
            crate::cxx::operator_delete(b.cast(), (*ret)[2] as usize - b as usize);
        }
    }));
    if cnt != 0 {
        let b = crate::cxx::operator_new(cnt * 8).cast::<i64>();
        *ret = [b, b, b.add(cnt)];
    }
    for i in 0..cnt {
        let k = crate::array_backlink::get_backlink(leaf.p, row, i);
        // push_back: the capacity was reserved
        *(*ret)[1] = k;
        (*ret)[1] = (*ret)[1].add(1);
    }
    g.disarm();
    ret
}

/// `bool Obj::has_backlinks(bool only_strong_links) const`
#[export_name = "_ZNK5realm3Obj13has_backlinksEb"]
pub unsafe extern "C-unwind" fn has_backlinks(this: *const Obj, only_strong: u32) -> bool {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let only_strong: bool = only_strong as u8 != 0;
    let target_table = tref_deref(&(*this).table);
    if only_strong && !table_is_embedded(target_table) {
        return false;
    }
    for_each_backlink_column(tarrow(this), |bl| get_backlink_cnt(this, bl) != 0)
}

/// `void Obj::add_backlink(ColKey, ObjKey)`
#[export_name = "_ZN5realm3Obj12add_backlinkENS_6ColKeyENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn add_backlink(this: *mut Obj, col: i64, origin_key: i64) {
    let alloc = get_alloc(this);
    bump_content_version(alloc);
    let mut f = Fields::new(alloc);
    let fields = f.get(this);
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Backlink, alloc);
    leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), col_idx(col) as usize + 1);
    leaf.init_from_parent();
    crate::array_backlink::add(leaf.p, (*this).row, origin_key);
    sync(this, fields);
}

/// `bool Obj::remove_one_backlink(ColKey, ObjKey)`
#[export_name = "_ZN5realm3Obj19remove_one_backlinkENS_6ColKeyENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn remove_one_backlink(this: *mut Obj, col: i64, origin_key: i64) -> bool {
    let alloc = get_alloc(this);
    bump_content_version(alloc);
    let mut f = Fields::new(alloc);
    let fields = f.get(this);
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Backlink, alloc);
    leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), col_idx(col) as usize + 1);
    leaf.init_from_parent();
    let ret = crate::array_backlink::remove(leaf.p, (*this).row, origin_key);
    sync(this, fields);
    ret
}

/// `void Obj::set_backlink(ColKey, ObjLink) const`
#[export_name = "_ZNK5realm3Obj12set_backlinkENS_6ColKeyENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn set_backlink_export(this: *const Obj, col: i64, key: i64, table: u64) {
    set_backlink(this as *mut Obj, col, ObjLink { key, table })
}
pub(crate) unsafe fn set_backlink(o: *mut Obj, col: i64, new_link: ObjLink) {
    if !new_link.truthy() {
        return;
    }
    let target_table = group_get_table(table_get_parent_group(tarrow(o)), new_link.table_key());
    let t = col_type(col);
    let bl = if t == CT_TYPEDLINK || t == CT_MIXED || col_has(col, ATTR_DICTIONARY) {
        let bl = table_find_or_add_backlink_column(tref_arrow(&target_table), col, table_key(tarrow(o)));
        update_if_needed(o);
        bl
    } else {
        table_get_opposite_column(tarrow(o), col)
    };
    let key = new_link.key;
    let tt = tref_arrow(&target_table);
    let mut target_obj = if key_unresolved(key) {
        tree_try_get_obj(table_tombstones(tt), key)
    } else {
        tree_try_get_obj(table_clusters(tt), key)
    };
    if !target_obj.truthy() {
        throw_invalid_argument(crate::error_codes::code::KeyNotFound, b"Target object not found");
    }
    add_backlink(&mut target_obj, bl, (*o).key);
}

/// `bool Obj::replace_backlink(ColKey, ObjLink, ObjLink, CascadeState&) const`
#[export_name = "_ZNK5realm3Obj16replace_backlinkENS_6ColKeyENS_7ObjLinkES2_RNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn replace_backlink_export(this: *const Obj, col: i64, ok: i64, ot: u64, nk: i64, nt: u64, state: *mut u8) -> bool {
    replace_backlink(this as *mut Obj, col, ObjLink { key: ok, table: ot }, ObjLink { key: nk, table: nt }, state)
}
pub(crate) unsafe fn replace_backlink(o: *mut Obj, col: i64, old_link: ObjLink, new_link: ObjLink, state: *mut u8) -> bool {
    let recurse = remove_backlink(o, col, old_link, state);
    set_backlink(o, col, new_link);
    recurse
}

/// `bool Obj::remove_backlink(ColKey, ObjLink, CascadeState&) const`
#[export_name = "_ZNK5realm3Obj15remove_backlinkENS_6ColKeyENS_7ObjLinkERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn remove_backlink_export(this: *const Obj, col: i64, key: i64, table: u64, state: *mut u8) -> bool {
    remove_backlink(this as *mut Obj, col, ObjLink { key, table }, state)
}
pub(crate) unsafe fn remove_backlink(o: *mut Obj, col: i64, old_link: ObjLink, state: *mut u8) -> bool {
    if !old_link.truthy() {
        return false;
    }
    let old_key = old_link.key;
    let mut target_obj = Obj::null();
    group_get_object(&mut target_obj, table_get_parent_group(tarrow(o)), old_link.key, old_link.table);
    let target_table = target_obj.table;
    let t = col_type(col);
    let bl = if t == CT_TYPEDLINK || t == CT_MIXED || col_has(col, ATTR_DICTIONARY) {
        table_find_or_add_backlink_column(tref_arrow(&target_table), col, table_key(tarrow(o)))
    } else {
        table_get_opposite_column(tarrow(o), col)
    };
    let strong_links = table_is_embedded(tref_arrow(&target_table));
    let is_unres = key_unresolved(old_key);
    let last_removed = remove_one_backlink(&mut target_obj, bl, (*o).key);
    if is_unres {
        if last_removed && !has_backlinks(&target_obj, (false) as u32) {
            cluster_tree_erase(table_tombstones(tref_arrow(&target_table)), old_key, state);
        }
    } else {
        let mut b: crate::cluster::ObjBuf = core::mem::transmute(target_obj);
        return crate::cluster::enqueue_for_cascade(state, &mut b, strong_links, last_removed);
    }
    false
}

/// `TableView Obj::get_backlink_view(TableRef src_table, ColKey src_col_key) const`:
/// the inlined `TableView(src_table, src_col_key, *this)` and `do_sync()`.
#[export_name = "_ZNK5realm3Obj17get_backlink_viewENS_8TableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn get_backlink_view(ret: *mut u8, this: *const Obj, t_ptr: *mut u8, t_ver: u64, col: i64) -> *mut u8 {
    core::ptr::write_bytes(ret, 0, L::TableView_SIZE);
    *fld::<*const u8>(ret, 0) = (&raw const TABLE_VIEW_VTABLE).cast::<u8>().add(0x10);
    *fld::<TRef>(ret, L::TableView_m_table) = TRef { ptr: t_ptr, ver: t_ver };
    *fld::<i64>(ret, L::TableView_m_source_column_key) = col;
    *fld::<Obj>(ret, L::TableView_m_linked_obj) = *this;
    *fld::<*const u8>(ret, L::TableView_m_descriptor_ordering) = (&raw const DESCRIPTOR_ORDERING_VTABLE).cast::<u8>().add(0x10);
    *fld::<i64>(ret, L::TableView_m_limit) = -1;
    // m_key_values.create(); the race detector
    *fld::<u8>(ret, 0x170) = 1;
    let g = Guard(Some(|| table_view_d1(ret)));
    let tr = ret.add(L::TableView_m_table).cast::<TRef>();
    if tref_bool(tr) {
        let cv = allocator_get_content_version(const_tref_arrow(tr));
        let tk = table_key(const_tref_arrow(tr));
        seen_versions_push(ret.add(L::TableView_m_last_seen_versions), tk, cv);
        let ot = (*this).table;
        let cv2 = allocator_get_content_version(tref_arrow(&ot));
        let tk2 = table_key(tref_arrow(&ot));
        seen_versions_push(ret.add(L::TableView_m_last_seen_versions), tk2, cv2);
    }
    table_view_do_sync(ret);
    g.disarm();
    ret
}

/// `m_last_seen_versions.emplace_back(TableKey, uint64_t)` (16-byte elements).
unsafe fn seen_versions_push(v: *mut u8, tk: u32, cv: u64) {
    let v = v.cast::<[*mut u8; 3]>();
    let [begin, end, cap] = *v;
    if end != cap {
        *end.cast::<u32>() = tk;
        *end.add(8).cast::<u64>() = cv;
        (*v)[1] = end.add(16);
        return;
    }
    let n = (end as usize - begin as usize) / 16;
    const MAX: usize = isize::MAX as usize / 16;
    if n == MAX {
        crate::query_engine::throw_length_error(b"vector::_M_realloc_append\0".as_ptr());
    }
    let len = core::cmp::min(n + core::cmp::max(n, 1), MAX);
    let nb = crate::cxx::operator_new(len * 16);
    *nb.add(n * 16).cast::<u32>() = tk;
    *nb.add(n * 16 + 8).cast::<u64>() = cv;
    for i in 0..n {
        *nb.add(i * 16).cast::<u32>() = *begin.add(i * 16).cast::<u32>();
        *nb.add(i * 16 + 8).cast::<u64>() = *begin.add(i * 16 + 8).cast::<u64>();
    }
    if !begin.is_null() {
        crate::cxx::operator_delete(begin, cap as usize - begin as usize);
    }
    *v = [nb, nb.add((n + 1) * 16), nb.add(len * 16)];
}

// ---------------------------------------------------------------------------
// LinkTranslator subclasses
// ---------------------------------------------------------------------------

/// A `LinkTranslator` subclass: the base (vptr, origin `Obj`, column) and
/// the subclass members.
#[repr(C)]
pub(crate) struct Translator<E> {
    vptr: *const u8,
    pub(crate) origin: Obj,
    pub(crate) col: i64,
    pub(crate) extra: E,
}
const _: () = assert!(core::mem::offset_of!(Translator<()>, origin) == 8);
const _: () = assert!(core::mem::offset_of!(Translator<()>, col) == 0x48);
const _: () = assert!(core::mem::size_of::<Translator<()>>() == 0x50);

impl<E> Translator<E> {
    pub(crate) unsafe fn new(vt: &'static [Slot; 9], origin: Obj, col: i64, extra: E) -> Self {
        let mut t = core::mem::MaybeUninit::<Translator<E>>::uninit();
        let p = t.as_mut_ptr();
        lt::link_translator_c2(p.cast(), lt::ObjVal(core::mem::transmute::<Obj, [u64; 8]>(origin)), col);
        (*p).vptr = vt.as_ptr().cast::<u8>().add(0x10);
        core::ptr::write(&raw mut (*p).extra, extra);
        t.assume_init()
    }
    pub(crate) unsafe fn run(&mut self) {
        lt::run((self as *mut Self).cast());
    }
}

#[inline]
unsafe fn tr<'a, E>(this: *mut u8) -> &'a mut Translator<E> {
    &mut *this.cast::<Translator<E>>()
}

/// `nullify_linklist<ObjKey>(obj, col, target)`
unsafe fn nullify_linklist(obj: *mut Obj, col: i64, target: i64) {
    let mut l = [0u64; LST_OBJKEY_SIZE / 8];
    let p: *mut u8 = l.as_mut_ptr().cast();
    lt::lst_objkey_c1(p, col);
    let _g = Guard(Some(|| lt::realm_rs_lt_lst_objkey_d1(p)));
    lt::cbi_lst_set_owner(p, obj.cast(), col);
    let ndx = lst_objkey_find_first(p, &target);
    let repl = get_replication(obj);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize) = core::mem::transmute(vfn(repl, R_LINK_LIST_NULLIFY));
        f(repl, p, ndx);
    }
    let tree = *fld::<*mut u8>(p, LST_TREE);
    let erase: unsafe extern "C-unwind" fn(*mut u8, usize) = core::mem::transmute(vfn(tree, BPT_ERASE));
    erase(tree, ndx);
}

/// `nullify_set<T>(obj, col, target)` for `Set<ObjKey>` / `Set<Mixed>`.
unsafe fn nullify_set(obj: *mut Obj, col: i64, target: Mixed, objkey: bool) {
    let vt = if objkey { &raw const lt::SET_OBJKEY_VTABLE } else { &raw const lt::SET_MIXED_VTABLE };
    let mut s = SetBuf::new(vt);
    let p = s.ptr();
    lt::set_init_at(p, vt, col);
    s.armed = true;
    if !col_has(col, ATTR_SET) {
        lt::throw_property_not_a_set();
    }
    if objkey {
        lt::check_column_type_objkey(col);
    } else if col != COL_NULL && col_type(col) != CT_MIXED {
        super::collections::throw_invalid_column_key();
    }
    lt::cbi_set_set_owner(p, obj.cast(), col);
    let ndx = if objkey { set_objkey_find(p, m_key(&target)) } else { set_mixed_find(p, target) };
    let repl = get_replication(obj);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed) = core::mem::transmute(vfn(repl, R_SET_ERASE));
        f(repl, p, ndx, target);
    }
    let tree = *fld::<*mut u8>(p, SET_TREE);
    let erase: unsafe extern "C-unwind" fn(*mut u8, usize) = core::mem::transmute(vfn(tree, BPT_ERASE));
    erase(tree, ndx);
}

type LnState = ObjLink;

pub(crate) unsafe extern "C-unwind" fn ln_on_list_of_links(this: *mut u8, _ll: *mut u8) {
    let t = tr::<LnState>(this);
    nullify_linklist(&mut t.origin, t.col, t.extra.key);
}
pub(crate) unsafe extern "C-unwind" fn ln_on_list_of_mixed(this: *mut u8, list: *mut u8) {
    let t = tr::<LnState>(this);
    lst_mixed_nullify(list, t.extra.key, t.extra.table);
}
pub(crate) unsafe extern "C-unwind" fn ln_on_set_of_links(this: *mut u8, _s: *mut u8) {
    let t = tr::<LnState>(this);
    nullify_set(&mut t.origin, t.col, mixed_key(t.extra.key), true);
}
pub(crate) unsafe extern "C-unwind" fn ln_on_set_of_mixed(this: *mut u8, _s: *mut u8) {
    let t = tr::<LnState>(this);
    nullify_set(&mut t.origin, t.col, mixed_link(t.extra), false);
}
pub(crate) unsafe extern "C-unwind" fn ln_on_dictionary(this: *mut u8, dict: *mut u8) {
    let t = tr::<LnState>(this);
    dictionary_nullify(dict, t.extra.key, t.extra.table);
}
/// `nullify_single_link<ObjKey>(col, key)`
pub(crate) unsafe extern "C-unwind" fn ln_on_link_property(this: *mut u8, col: i64) {
    let t = tr::<LnState>(this);
    let o: *mut Obj = &mut t.origin;
    let alloc = get_alloc(o);
    let mut f = Fields::new(alloc);
    let fields = f.get(o);
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Key, alloc);
    leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), col_idx(col) as usize + 1);
    leaf.init_from_parent();
    // links.set(m_row_ndx, ObjKey{}): stored as value + 1
    leaf.base().set((*o).row, 0);
    sync(o, fields);
    repl_nullify_link(o, col);
}
pub(crate) unsafe extern "C-unwind" fn ln_on_mixed_property(this: *mut u8, col: i64) {
    let t = tr::<LnState>(this);
    nullify_single_link_mixed(&mut t.origin, col, mixed_link(t.extra));
}

/// `repl->nullify_link(m_table.unchecked_ptr(), col, m_key)`
unsafe fn repl_nullify_link(o: *mut Obj, col: i64) {
    let repl = get_replication(o);
    if !repl.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i64) = core::mem::transmute(vfn(repl, R_NULLIFY_LINK));
        f(repl, tp(o), col, (*o).key);
    }
}

/// `template <> void Obj::nullify_single_link<Mixed>(ColKey, Mixed)`
#[export_name = "_ZN5realm3Obj19nullify_single_linkINS_5MixedEEEvNS_6ColKeyET_"]
pub unsafe extern "C-unwind" fn nullify_single_link_mixed_export(this: *mut Obj, col: i64, target: Mixed) {
    nullify_single_link_mixed(this, col, target)
}
unsafe fn nullify_single_link_mixed(o: *mut Obj, col: i64, target: Mixed) {
    let alloc = get_alloc(o);
    let mut f = Fields::new(alloc);
    let fields = f.get(o);
    let mut buf = LeafBuf::new();
    let leaf = buf.construct(Kind::Mixed, alloc);
    leaf.set_parent(fields.add(L::Array_ARRAYPARENT_BASE), col_idx(col) as usize + 1);
    leaf.init_from_parent();
    let mut val = mixed_null();
    crate::array_mixed::get(&mut val, leaf.p, (*o).row);
    if m_is(&val, MT_TYPEDLINK) {
        // REALM_ASSERT(val == target): the comparison is still evaluated
        let _ = crate::mixed::compare(&val, &target);
        crate::array_mixed::set(leaf.p, (*o).row, mixed_null());
        sync(o, fields);
        repl_nullify_link(o, col);
    } else if m_is(&val, MT_DICTIONARY) {
        let mut d = DictionaryBuf::new();
        super::collections::dictionary_c1(d.ptr(), o, col);
        d.armed = true;
        let l = m_link(&target);
        dictionary_nullify(d.ptr(), l.key, l.table);
    } else if m_is(&val, MT_LIST) {
        let mut l = LstMixedBuf::new();
        super::collections::lst_mixed_c1(l.ptr(), o, col);
        l.armed = true;
        let k = m_link(&target);
        lst_mixed_nullify(l.ptr(), k.key, k.table);
    }
}

/// `void Obj::nullify_link(ColKey, ObjLink) &&`
#[export_name = "_ZNO5realm3Obj12nullify_linkENS_6ColKeyENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn nullify_link(this: *mut Obj, col: i64, key: i64, table: u64) {
    let mut n = Translator::new(&rtti::LINK_NULLIFIER_VTABLE, *this, col, ObjLink { key, table });
    n.run();
    bump_content_version(get_alloc(this));
}

// --- LinkReplacer ----------------------------------------------------------

/// `const Obj& m_dest_orig, m_dest_replace`
#[repr(C)]
struct LrState {
    dest_orig: *const Obj,
    dest_replace: *const Obj,
}
const _: () = assert!(core::mem::size_of::<Translator<LrState>>() == 0x60);

/// `LnkLst` built by `Obj::get_linklist(col)` in a stack buffer.
struct LnkLstBuf([u64; L::LnkLst_SIZE / 8], bool);
impl LnkLstBuf {
    unsafe fn build(&mut self, obj: *const Obj, col: i64) {
        let p: *mut u8 = self.0.as_mut_ptr().cast();
        let vt = (&raw const lt::LNKLST_VTABLE).cast::<u8>();
        *fld::<*const u8>(p, 0) = vt.add(0x10);
        *fld::<*const u8>(p, 8) = vt.add(0x1d8);
        let base = Guard(Some(|| lt::realm_rs_lt_ocb_lst_d2(p)));
        lt::lst_objkey_c1(p.add(LL_LIST), col);
        base.disarm();
        self.1 = true;
        lt::cbi_lst_set_owner(p.add(LL_LIST), obj.cast(), col);
    }
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
impl Drop for LnkLstBuf {
    fn drop(&mut self) {
        if self.1 {
            unsafe {
                let p = self.ptr();
                let vt = (&raw const lt::LNKLST_VTABLE).cast::<u8>();
                *fld::<*const u8>(p, 0) = vt.add(0x10);
                *fld::<*const u8>(p, 8) = vt.add(0x1d8);
                lt::realm_rs_lt_lst_objkey_d1(p.add(LL_LIST));
                lt::realm_rs_lt_ocb_lst_d2(p);
            }
        }
    }
}

pub(crate) unsafe extern "C-unwind" fn lr_on_list_of_links(this: *mut u8, _ll: *mut u8) {
    let t = tr::<LrState>(this);
    let mut ll = LnkLstBuf([0; L::LnkLst_SIZE / 8], false);
    ll.build(&t.origin, t.col);
    lnklst_replace_link(ll.ptr(), (*t.extra.dest_orig).key, (*t.extra.dest_replace).key);
}
pub(crate) unsafe extern "C-unwind" fn lr_on_list_of_mixed(this: *mut u8, list: *mut u8) {
    let t = tr::<LrState>(this);
    let n = (*t.extra.dest_replace).link();
    let o = (*t.extra.dest_orig).link();
    lst_mixed_replace_link(list, o.key, o.table, n.key, n.table);
}
/// `replace_in_linkset<T>(obj, col, target, replacement)`
unsafe fn replace_in_linkset(obj: *mut Obj, col: i64, target: Mixed, replacement: Mixed, objkey: bool) {
    let vt = if objkey { &raw const lt::SET_OBJKEY_VTABLE } else { &raw const lt::SET_MIXED_VTABLE };
    let mut s = SetBuf::new(vt);
    let p = s.ptr();
    lt::set_init_at(p, vt, col);
    s.armed = true;
    if !col_has(col, ATTR_SET) {
        lt::throw_property_not_a_set();
    }
    if objkey {
        lt::check_column_type_objkey(col);
    } else if col != COL_NULL && col_type(col) != CT_MIXED {
        super::collections::throw_invalid_column_key();
    }
    lt::cbi_set_set_owner(p, obj.cast(), col);
    if objkey {
        let _ = set_objkey_find(p, m_key(&target));
        set_objkey_erase(p, m_key(&target));
        set_objkey_insert(p, m_key(&replacement));
    } else {
        let _ = set_mixed_find(p, target);
        set_mixed_erase(p, target);
        set_mixed_insert(p, replacement);
    }
}
pub(crate) unsafe extern "C-unwind" fn lr_on_set_of_links(this: *mut u8, _s: *mut u8) {
    let t = tr::<LrState>(this);
    let a = mixed_key((*t.extra.dest_orig).key);
    let b = mixed_key((*t.extra.dest_replace).key);
    replace_in_linkset(&mut t.origin, t.col, a, b, true);
}
pub(crate) unsafe extern "C-unwind" fn lr_on_set_of_mixed(this: *mut u8, _s: *mut u8) {
    let t = tr::<LrState>(this);
    let b = mixed_link((*t.extra.dest_replace).link());
    let a = mixed_link((*t.extra.dest_orig).link());
    replace_in_linkset(&mut t.origin, t.col, a, b, false);
}
pub(crate) unsafe extern "C-unwind" fn lr_on_dictionary(this: *mut u8, dict: *mut u8) {
    let t = tr::<LrState>(this);
    let n = (*t.extra.dest_replace).link();
    let o = (*t.extra.dest_orig).link();
    dictionary_replace_link(dict, o.key, o.table, n.key, n.table);
}
pub(crate) unsafe extern "C-unwind" fn lr_on_link_property(this: *mut u8, col: i64) {
    let t = tr::<LrState>(this);
    let new_key = (*t.extra.dest_replace).key;
    let o: *mut Obj = &mut t.origin;
    super::set::set_int(o, col_idx(col), new_key.wrapping_add(1));
    let repl = get_replication(o);
    if !repl.is_null() {
        repl_set(repl, tp(o), col, (*o).key, mixed_key(new_key), false);
    }
}
pub(crate) unsafe extern "C-unwind" fn lr_on_mixed_property(this: *mut u8, col: i64) {
    let t = tr::<LrState>(this);
    let o: *mut Obj = &mut t.origin;
    let val = any_at(o, col);
    if m_is(&val, MT_DICTIONARY) {
        let mut d = DictionaryBuf::new();
        super::collections::dictionary_c1(d.ptr(), o, t.col);
        d.armed = true;
        let n = (*t.extra.dest_replace).link();
        let ol = (*t.extra.dest_orig).link();
        dictionary_replace_link(d.ptr(), ol.key, ol.table, n.key, n.table);
    } else if m_is(&val, MT_LIST) {
        let mut l = LstMixedBuf::new();
        super::collections::lst_mixed_c1(l.ptr(), o, t.col);
        l.armed = true;
        let n = (*t.extra.dest_replace).link();
        let ol = (*t.extra.dest_orig).link();
        lst_mixed_replace_link(l.ptr(), ol.key, ol.table, n.key, n.table);
    } else {
        super::set::set_mixed(o, col, mixed_link((*t.extra.dest_replace).link()), (false) as u32);
    }
}

/// `void Obj::assign_pk_and_backlinks(Obj& other)`
#[export_name = "_ZN5realm3Obj23assign_pk_and_backlinksERS0_"]
pub unsafe extern "C-unwind" fn assign_pk_and_backlinks(this: *mut Obj, other: *mut Obj) {
    let col_pk = table_get_primary_key_column(tarrow(this));
    if col_pk != COL_NULL {
        let val = any_at(other, col_pk);
        super::set::set_any(this, col_pk, val, (false) as u32);
    }
    let nb_tombstones = tombstones_size(tarrow(this));
    for_each_backlink_column(tarrow(this), |col| {
        if nb_tombstones != tombstones_size(tarrow(this)) {
            return true;
        }
        let tt = table_get_opposite_table(tarrow(this), col);
        let c = table_get_opposite_column(tarrow(this), col);
        let mut backlinks = [core::ptr::null_mut::<i64>(); 3];
        get_all_backlinks(&mut backlinks, other, col);
        let _free = Guard(Some(|| {
            if !backlinks[0].is_null() {
                crate::cxx::operator_delete(backlinks[0].cast(), backlinks[2] as usize - backlinks[0] as usize);
            }
        }));
        if col_type(c) == CT_LINK && !(col_has(c, ATTR_DICTIONARY) || col_has(c, ATTR_SET)) {
            let idx = col_idx(col);
            let other_val = get_int(other, idx);
            super::set::set_int(this, idx, other_val);
            super::set::set_int(other, idx, 0);
        }
        let mut p = backlinks[0];
        while p != backlinks[1] {
            let bl = *p;
            p = p.add(1);
            let linking_obj = table_get_object(tref_arrow(&tt), bl);
            let mut r = Translator::new(&rtti::LINK_REPLACER_VTABLE, linking_obj, c, LrState { dest_orig: other, dest_replace: this });
            r.run();
        }
        false
    });
}

/// `m_tombstones->size()` (`ClusterTree::m_size`)
unsafe fn tombstones_size(t: *const u8) -> usize {
    *fld::<usize>(table_tombstones(t), L::ClusterTree_m_size)
}

// --- EmbeddedObjectLinkMigrator ---------------------------------------------

#[repr(C)]
struct EmState {
    dest_orig: Obj,
    dest_replace: Obj,
}
const _: () = assert!(core::mem::size_of::<Translator<EmState>>() == 0x50 + 2 * L::Obj_SIZE);

pub(crate) unsafe extern "C-unwind" fn em_on_list_of_links(this: *mut u8, list: *mut u8) {
    let t = tr::<EmState>(this);
    let n = lnklst_find_first(list, &t.extra.dest_orig.key);
    // LnkLst::set(n, value), inline
    let value = t.extra.dest_replace.key;
    let lst = list.add(LL_LIST);
    let owner = lst.add(0x30).cast::<Obj>();
    let col = *fld::<i64>(lst, 0x88);
    let target = get_target_table(owner, col);
    if table_is_embedded(tref_arrow(&target)) && value != NULL_KEY {
        let class_name = table_get_class_name(tref_arrow(&(*owner).table));
        let prop = collection_base_get_property_name(list);
        throw_illegal_operation_fmt(
            c"Cannot insert an already managed object into list of embedded objects '%1.%2'",
            &[super::set::string_printable(class_name), super::set::string_printable(prop)],
        );
    }
    // update_if_needed(): nothing changed since find_first
    let real = virtual2real(list.add(LL_UNRESOLVED), n);
    lst_objkey_set(lst, real, value);
}
pub(crate) unsafe extern "C-unwind" fn em_on_dictionary(this: *mut u8, dict: *mut u8) {
    let t = tr::<EmState>(this);
    let pos = dictionary_find_any(dict, mixed_link(t.extra.dest_orig.link()));
    let mut key = mixed_null();
    dictionary_get_key(&mut key, dict, pos);
    let mut res = [0u64; 10];
    dictionary_insert(res.as_mut_ptr().cast(), dict, key, mixed_link(t.extra.dest_replace.link()));
}
pub(crate) unsafe extern "C-unwind" fn em_on_link_property(this: *mut u8, col: i64) {
    let t = tr::<EmState>(this);
    super::set::set_key(&mut t.origin, col, t.extra.dest_replace.key, (false) as u32);
}
pub(crate) unsafe extern "C-unwind" fn em_on_set_of_links(_this: *mut u8, _s: *mut u8) {
    unreachable_code(1916)
}
pub(crate) unsafe extern "C-unwind" fn em_on_set_of_mixed(this: *mut u8, set: *mut u8) {
    let t = tr::<EmState>(this);
    set_mixed_erase(set, mixed_link(t.extra.dest_orig.link()));
    set_mixed_insert(set, mixed_link(t.extra.dest_replace.link()));
}
pub(crate) unsafe extern "C-unwind" fn em_on_list_of_mixed(this: *mut u8, list: *mut u8) {
    let t = tr::<EmState>(this);
    let v = mixed_link(t.extra.dest_orig.link());
    let n = lst_mixed_find_first(list, &v);
    lst_mixed_insert(list, n, mixed_link(t.extra.dest_replace.link()));
}
pub(crate) unsafe extern "C-unwind" fn em_on_mixed_property(this: *mut u8, col: i64) {
    let t = tr::<EmState>(this);
    let v = mixed_link(t.extra.dest_replace.link());
    super::set::set_any(&mut t.origin, col, v, (false) as u32);
}

/// `void Obj::handle_multiple_backlinks_during_schema_migration()`
#[export_name = "_ZN5realm3Obj49handle_multiple_backlinks_during_schema_migrationEv"]
pub unsafe extern "C-unwind" fn handle_multiple_backlinks_during_schema_migration(this: *mut Obj) {
    // converters::EmbeddedObjectConverter: one vector of 128-byte entries
    let mut tracker = [core::ptr::null_mut::<u8>(); 3];
    let tv = tracker.as_mut_ptr();
    let tracker_p = tv.cast::<u8>();
    let _free = Guard(Some(|| {
        let [b, _, cap] = *tv.cast::<[*mut u8; 3]>();
        if !b.is_null() {
            crate::cxx::operator_delete(b, cap as usize - b as usize);
        }
    }));
    for_each_backlink_column(tarrow(this), |col| {
        let opposite_table = table_get_opposite_table(tarrow(this), col);
        let opposite_column = table_get_opposite_column(tarrow(this), col);
        let mut backlinks = [core::ptr::null_mut::<i64>(); 3];
        get_all_backlinks(&mut backlinks, this, col);
        let _f = Guard(Some(|| {
            if !backlinks[0].is_null() {
                crate::cxx::operator_delete(backlinks[0].cast(), backlinks[2] as usize - backlinks[0] as usize);
            }
        }));
        let mut p = backlinks[0];
        while p != backlinks[1] {
            let backlink = *p;
            p = p.add(1);
            let mut obj = Obj::null();
            let fv = [0usize; 3];
            table_create_object(&mut obj, tarrow(this), NULL_KEY, fv.as_ptr().cast());
            eoc_track(tracker_p, this, &obj);
            let linking_obj = table_get_object(tref_arrow(&opposite_table), backlink);
            let mut m = Translator::new(
                &rtti::EMBEDDED_MIGRATOR_VTABLE,
                linking_obj,
                opposite_column,
                EmState { dest_orig: *this, dest_replace: obj },
            );
            m.run();
        }
        eoc_process_pending(tracker_p);
        false
    });
}
