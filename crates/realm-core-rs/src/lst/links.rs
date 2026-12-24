//! The `Lst<T>` specialisations that maintain more than the tree: the string
//! index of a `Lst<StringData>`, the backlinks of `Lst<ObjKey>` and
//! `Lst<ObjLink>` — and the out-of-line members of `LnkLst`.

use super::{col_key, get, rd, size, tree, KeyE, M};
use crate::collection_parent::elem::{LinkE, StrE};
use crate::abi::layout as L;
use crate::bpt;
use crate::collection_parent::elem::{Elem, Link, Str};
use crate::dictionary::{self as dict, Cascade, ObjLink};
use crate::obj::{Obj, TRef};
use crate::collection_parent::wr;
use crate::cxx::{operator_delete, operator_new};

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm5Table16get_string_indexENS_6ColKeyE"]
    fn table_get_string_index(t: *const u8, col: i64) -> *mut u8;
    #[link_name = "_ZN5realm11StringIndex6insertENS_6ObjKeyERKNS_5MixedE"]
    fn string_index_insert(index: *mut u8, key: i64, value: *const M);
    #[link_name = "_ZN5realm11StringIndex12erase_stringENS_6ObjKeyENS_10StringDataE"]
    fn string_index_erase_string(index: *mut u8, key: i64, value: Str);
    #[link_name = "_ZN5realm11StringIndex10erase_listENS_6ObjKeyERKNS_3LstINS_10StringDataEEE"]
    fn string_index_erase_list(index: *mut u8, key: i64, list: *const u8);
    #[link_name = "_ZN5realm13BPlusTreeNode16set_context_flagEb"]
    fn node_set_context_flag(node: *mut u8, b: bool);
    #[link_name = "_ZN5realm5_impl25check_for_last_unresolvedEPNS_9BPlusTreeINS_6ObjKeyEEE"]
    fn check_for_last_unresolved(tree: *mut u8);
    #[link_name = "_ZNK5realm3Obj12set_backlinkENS_6ColKeyENS_7ObjLinkE"]
    fn obj_set_backlink(obj: *const u8, col: i64, link: ObjLink);
    #[link_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
    fn obj_get_target_table(obj: *const u8, col: i64) -> TRef;
    #[link_name = "_ZNK5realm3Obj15get_replicationEv"]
    fn obj_get_replication(obj: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TRef) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn table_ref_deref(r: *const TRef) -> *mut u8;
    #[link_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
    fn table_get_opposite_column(t: *const u8, col: i64) -> i64;
    #[link_name = "_ZN5realm3Obj19remove_one_backlinkENS_6ColKeyENS_6ObjKeyE"]
    fn obj_remove_one_backlink(obj: *mut Obj, col: i64, origin: i64) -> bool;
    #[link_name = "_ZN5realm5Table13create_objectENS_6ObjKeyERKNS_11FieldValuesE"]
    fn table_create_object(ret: *mut Obj, t: *mut u8, key: i64, values: *const u8) -> *mut Obj;
    #[link_name = "_ZN5realm5Table20create_linked_objectEv"]
    fn table_create_linked_object(ret: *mut Obj, t: *mut u8) -> *mut Obj;
    #[link_name = "_ZN5realm5Table13remove_objectENS_6ObjKeyE"]
    fn table_remove_object(t: *mut u8, key: i64);
    #[link_name = "_ZN5realm5Table16batch_erase_rowsERKNS_9BPlusTreeINS_6ObjKeyEEE"]
    fn table_batch_erase_rows(t: *mut u8, keys: *const u8);
    #[link_name = "_ZN5realm5_impl17update_unresolvedERSt6vectorImSaImEEPKNS_9BPlusTreeINS_6ObjKeyEEE"]
    fn update_unresolved(vec: *mut u8, tree: *const u8);
    #[link_name = "_ZNK5realm14CollectionBase17get_property_nameEv"]
    fn collection_base_get_property_name(this: *const u8) -> crate::array_string_short::StringData;
    #[link_name = "_ZN5realm5_impl12virtual2realERKSt6vectorImSaImEEm"]
    fn virtual2real_vec(vec: *const u8, ndx: usize) -> usize;
}

/// `ObjKey::is_unresolved()`
#[inline]
fn unresolved(key: i64) -> bool {
    key < -1
}

/// `get_obj()` of a `Lst<T>` (final: its own `m_obj`).
#[inline]
unsafe fn obj(this: *const u8) -> *const u8 {
    this.add(super::OBJ)
}
/// `get_owner_key()`
#[inline]
unsafe fn owner_key(this: *const u8) -> i64 {
    rd(this, super::OBJ + L::Obj_m_key)
}
/// `m_tree->set_context_flag(b)`
#[inline]
unsafe fn set_context_flag(this: *const u8, b: bool) {
    node_set_context_flag(rd(tree(this), L::BPlusTreeBase_m_root), b);
}

/// `Mixed(StringData)`
fn str_mixed(v: Str) -> M {
    StrE::to_mixed(v)
}

// ---------------------------------------------------------------------------
// Lst<StringData>

/// `m_tree->for_all(...)` counting `old_value`, stopping once a second copy
/// is found.
unsafe fn count_upto_two(this: *const u8, old: &Str) -> usize {
    let mut nb_old = 0usize;
    bpt::for_all::<StrE>(tree(this), &mut |v| {
        if StrE::eq(&v, old) {
            nb_old += 1;
        }
        nb_old <= 1
    });
    nb_old
}

/// `void Lst<StringData>::do_insert(size_t, StringData)`
pub(crate) unsafe fn string_do_insert(this: *mut u8, ndx: usize, value: Str) {
    let index = table_get_string_index(dict::cp_get_table(dict::parent(this)).ptr, col_key(this));
    if !index.is_null() {
        // Inserting a value already present is idempotent
        let m = str_mixed(value);
        string_index_insert(index, owner_key(this), &m);
    }
    bpt::insert::<StrE>(tree(this), ndx, value);
}

/// `void Lst<StringData>::do_set(size_t, StringData)`
pub(crate) unsafe fn string_do_set(this: *mut u8, ndx: usize, value: Str) {
    let index = table_get_string_index(dict::get_table_unchecked(this), col_key(this));
    if !index.is_null() {
        let old_value = bpt::get::<StrE>(tree(this), ndx);
        if count_upto_two(this, &old_value) == 1 {
            // Remove last one
            string_index_erase_string(index, owner_key(this), old_value);
        }
        let m = str_mixed(value);
        string_index_insert(index, owner_key(this), &m);
    }
    bpt::set::<StrE>(tree(this), ndx, value);
}

/// `void Lst<StringData>::do_remove(size_t)`
pub(crate) unsafe fn string_do_remove(this: *mut u8, ndx: usize) {
    let index = table_get_string_index(dict::get_table_unchecked(this), col_key(this));
    if !index.is_null() {
        let old_value = bpt::get::<StrE>(tree(this), ndx);
        if count_upto_two(this, &old_value) == 1 {
            string_index_erase_string(index, owner_key(this), old_value);
        }
    }
    bpt::erase::<StrE>(tree(this), ndx);
}

/// `void Lst<StringData>::do_clear()`
pub(crate) unsafe fn string_do_clear(this: *mut u8) {
    let index = table_get_string_index(dict::get_table_unchecked(this), col_key(this));
    if !index.is_null() {
        string_index_erase_list(index, owner_key(this), this);
    }
    bpt::clear::<StrE>(tree(this));
}

// ---------------------------------------------------------------------------
// Lst<ObjKey>

/// `void Lst<ObjKey>::do_set(size_t, ObjKey)`
pub(crate) unsafe fn objkey_do_set(this: *mut u8, ndx: usize, target_key: i64) {
    let origin_table = dict::get_table_unchecked(this);
    let target_table_key = dict::table_get_opposite_table_key(origin_table, col_key(this));
    let old_key = super::do_get::<KeyE>(this, ndx, super::MSG_GET);
    let mut state = Cascade::with_mode(L::CascadeState_Mode_Strong as u32);
    let recurse = dict::replace_backlink(
        this,
        ObjLink { key: old_key, table: target_table_key, _pad: 0 },
        ObjLink { key: target_key, table: target_table_key, _pad: 0 },
        state.ptr(),
    );
    bpt::set::<KeyE>(tree(this), ndx, target_key);
    if recurse {
        dict::table_remove_recursive(origin_table, state.ptr());
    }
    if unresolved(target_key) {
        if !unresolved(old_key) {
            set_context_flag(this, true);
        }
    } else if unresolved(old_key) {
        // We might have removed the last unresolved link - check it
        check_for_last_unresolved(tree(this));
    }
}

/// `void Lst<ObjKey>::do_insert(size_t, ObjKey)`
pub(crate) unsafe fn objkey_do_insert(this: *mut u8, ndx: usize, target_key: i64) {
    let origin_table = dict::get_table_unchecked(this);
    let target_table_key = dict::table_get_opposite_table_key(origin_table, col_key(this));
    // set_backlink(col, link) = get_obj().set_backlink(...)
    let o = dict::cp_get_object(dict::parent(this));
    obj_set_backlink(o, col_key(this), ObjLink { key: target_key, table: target_table_key, _pad: 0 });
    bpt::insert::<KeyE>(tree(this), ndx, target_key);
    if unresolved(target_key) {
        set_context_flag(this, true);
    }
}

/// `void Lst<ObjKey>::do_remove(size_t)`
pub(crate) unsafe fn objkey_do_remove(this: *mut u8, ndx: usize) {
    let origin_table = dict::get_table_unchecked(this);
    let target_table_key = dict::table_get_opposite_table_key(origin_table, col_key(this));
    let old_key = super::do_get::<KeyE>(this, ndx, super::MSG_GET);
    let mode = if unresolved(old_key) { L::CascadeState_Mode_All } else { L::CascadeState_Mode_Strong };
    let mut state = Cascade::with_mode(mode as u32);
    let recurse = dict::remove_backlink(this, ObjLink { key: old_key, table: target_table_key, _pad: 0 }, state.ptr());
    bpt::erase::<KeyE>(tree(this), ndx);
    if recurse {
        dict::table_remove_recursive(origin_table, state.ptr());
    }
    if unresolved(old_key) {
        check_for_last_unresolved(tree(this));
    }
}

/// `void Lst<ObjKey>::do_clear()`
pub(crate) unsafe fn objkey_do_clear(this: *mut u8) {
    let origin_table = dict::get_table_unchecked(this);
    let target_table = obj_get_target_table(obj(this), col_key(this));
    let sz = size::<KeyE>(this);
    if !crate::obj::table_is_embedded(table_ref_arrow(&target_table)) {
        let mut ndx = sz;
        while ndx > 0 {
            ndx -= 1;
            objkey_do_set(this, ndx, -1);
            bpt::erase::<KeyE>(tree(this), ndx);
        }
        set_context_flag(this, false);
        return;
    }

    let target_table_key: u32 = rd(table_ref_arrow(&target_table), L::Table_m_key);
    let backlink_col = table_get_opposite_column(origin_table, col_key(this));
    let mut state = Cascade::with_mode(L::CascadeState_Mode_Strong as u32);
    for ndx in 0..sz {
        let target_key = bpt::get::<KeyE>(tree(this), ndx);
        let mut target_obj = crate::obj::table_get_object(table_ref_arrow(&target_table), target_key);
        obj_remove_one_backlink(&mut target_obj, backlink_col, owner_key(this));
        // state.m_to_be_deleted.emplace_back(target_table_key, target_key)
        let mut e = [0u8; 16];
        e[..4].copy_from_slice(&target_table_key.to_ne_bytes());
        e[8..].copy_from_slice(&target_key.to_ne_bytes());
        let v = &mut *(state.ptr().add(L::CascadeState_m_to_be_deleted) as *mut crate::cluster::RawVec);
        v.insert_at(16, v.len(16), e.as_ptr());
    }
    bpt::clear::<KeyE>(tree(this));
    set_context_flag(this, false);
    dict::table_remove_recursive(origin_table, state.ptr());
}

// ---------------------------------------------------------------------------
// Lst<ObjLink>

fn objlink(l: Link) -> ObjLink {
    ObjLink { key: l.key, table: l.table, _pad: 0 }
}

/// `void Lst<ObjLink>::do_set(size_t, ObjLink)`
pub(crate) unsafe fn objlink_do_set(this: *mut u8, ndx: usize, target_link: Link) {
    let old_link = get::<LinkE>(this, ndx);
    let mode = if unresolved(old_link.key) { L::CascadeState_Mode_All } else { L::CascadeState_Mode_Strong };
    let mut state = Cascade::with_mode(mode as u32);
    let recurse = dict::replace_backlink(this, objlink(old_link), objlink(target_link), state.ptr());
    bpt::set::<LinkE>(tree(this), ndx, target_link);
    if recurse {
        dict::table_remove_recursive(dict::get_table_unchecked(this), state.ptr());
    }
}

/// `void Lst<ObjLink>::do_insert(size_t, ObjLink)`
pub(crate) unsafe fn objlink_do_insert(this: *mut u8, ndx: usize, target_link: Link) {
    let o = dict::cp_get_object(dict::parent(this));
    obj_set_backlink(o, col_key(this), objlink(target_link));
    bpt::insert::<LinkE>(tree(this), ndx, target_link);
}

/// `void Lst<ObjLink>::do_remove(size_t)`
pub(crate) unsafe fn objlink_do_remove(this: *mut u8, ndx: usize) {
    let old_link = get::<LinkE>(this, ndx);
    let mode = if unresolved(old_link.key) { L::CascadeState_Mode_All } else { L::CascadeState_Mode_Strong };
    let mut state = Cascade::with_mode(mode as u32);
    let recurse = dict::remove_backlink(this, objlink(old_link), state.ptr());
    bpt::erase::<LinkE>(tree(this), ndx);
    if recurse {
        dict::table_remove_recursive(dict::get_table_unchecked(this), state.ptr());
    }
}

// ---------------------------------------------------------------------------
// LnkLst

const M_UNRESOLVED: usize = L::LnkLst_m_unresolved;
const M_LIST: usize = L::LnkLst_m_list;
const _: () = assert!(M_LIST == 0x28 && M_UNRESOLVED == 0x10);

#[inline]
unsafe fn list(this: *const u8) -> *mut u8 {
    this.add(M_LIST) as *mut u8
}
#[inline]
unsafe fn unres(this: *const u8) -> *mut u8 {
    this.add(M_UNRESOLVED) as *mut u8
}

/// `ObjCollectionBase<LstBase>::update_if_needed()`: the list's status, then
/// the unresolved index list.
unsafe fn lnk_update_if_needed(this: *mut u8) -> i32 {
    let status = super::update_if_needed::<KeyE>(list(this));
    match status {
        super::DETACHED => {
            // clear_unresolved()
            let v = unres(this);
            crate::collection_parent::wr::<*mut u8>(v, 8, rd(v, 0));
        }
        super::UPDATED => update_unresolved(unres(this), tree(list(this))),
        _ => {}
    }
    status
}

/// `LnkLst::size()` (inline)
pub(crate) unsafe fn lnk_size(this: *mut u8) -> usize {
    lnk_update_if_needed(this);
    let sz = size::<KeyE>(list(this));
    let start: usize = rd(unres(this), 0);
    let finish: usize = rd(unres(this), 8);
    sz - (finish - start) / 8
}

/// `ObjKey LnkLst::get(size_t ndx) const` (inline): the bounds check against
/// `size()`, then the tree entry at the real index.
pub(crate) unsafe fn lnk_get(this: *mut u8, ndx: usize) -> i64 {
    let sz = lnk_size(this);
    super::validate_index(this, super::MSG_GET, ndx, sz);
    bpt::get::<KeyE>(tree(list(this)), virtual2real_vec(unres(this), ndx))
}

/// The check `LnkLst::insert` and `LnkLst::set` (inline) start with:
/// `get_target_table()->is_embedded() && value != ObjKey()` throws.
unsafe fn lnk_check_not_embedded(this: *mut u8, value: i64) {
    let l = list(this);
    let tt = obj_get_target_table(obj(l), col_key(l));
    if crate::obj::table_is_embedded(table_ref_arrow(&tt)) && value != -1 {
        let prop = collection_base_get_property_name(this);
        let class_name = crate::obj::table_get_class_name(table_ref_arrow(&(*(obj(l) as *const Obj)).table));
        crate::obj::throw_illegal_operation_fmt(
            c"Cannot insert an already managed object into list of embedded objects '%1.%2'",
            &[crate::obj::set::string_printable(class_name), crate::obj::set::string_printable(prop)],
        );
    }
}

/// `void LnkLst::insert(size_t ndx, ObjKey value)` (inline)
pub(crate) unsafe fn lnk_insert(this: *mut u8, ndx: usize, value: i64) {
    lnk_check_not_embedded(this, value);
    lnk_update_if_needed(this);
    super::insert::<KeyE>(list(this), virtual2real_vec(unres(this), ndx), value);
    update_unresolved(unres(this), tree(list(this)));
}

/// `ObjKey LnkLst::set(size_t ndx, ObjKey value)` (inline)
pub(crate) unsafe fn lnk_set(this: *mut u8, ndx: usize, value: i64) -> i64 {
    lnk_check_not_embedded(this, value);
    lnk_update_if_needed(this);
    super::set::<KeyE>(list(this), virtual2real_vec(unres(this), ndx), value)
}

/// `Obj LnkLst::get_object(size_t ndx) const` (inline): the key first, then
/// `get_target_table()->get_object(key)`.
pub(crate) unsafe fn lnk_get_object(this: *mut u8, ndx: usize) -> Obj {
    let key = lnk_get(this, ndx);
    let l = list(this);
    let tt = obj_get_target_table(obj(l), col_key(l));
    crate::obj::table_get_object(table_ref_arrow(&tt), key)
}

/// `Table& t = *get_target_table(); t.is_embedded() ? t.create_linked_object()
/// : t.create_object()`
unsafe fn create_target(ret: *mut Obj, this: *mut u8) {
    let l = list(this);
    let tt = obj_get_target_table(obj(l), col_key(l));
    let t = table_ref_deref(&tt);
    if crate::obj::table_is_embedded(t) {
        table_create_linked_object(ret, t);
    } else {
        // FieldValues{} is an empty std::vector
        let values = [0u64; 3];
        table_create_object(ret, t, -1, values.as_ptr().cast());
    }
}

/// `Obj LnkLst::create_and_insert_linked_object(size_t)`
#[export_name = "_ZN5realm6LnkLst31create_and_insert_linked_objectEm"]
pub unsafe extern "C-unwind" fn lnklst_create_and_insert_linked_object(ret: *mut Obj, this: *mut u8, ndx: usize) -> *mut Obj {
    create_target(ret, this);
    super::insert::<KeyE>(list(this), ndx, (*ret).key);
    ret
}

/// `Obj LnkLst::create_and_set_linked_object(size_t)`
#[export_name = "_ZN5realm6LnkLst28create_and_set_linked_objectEm"]
pub unsafe extern "C-unwind" fn lnklst_create_and_set_linked_object(ret: *mut Obj, this: *mut u8, ndx: usize) -> *mut Obj {
    create_target(ret, this);
    super::set::<KeyE>(list(this), ndx, (*ret).key);
    ret
}

/// `void LnkLst::remove_target_row(size_t)`
#[export_name = "_ZN5realm6LnkLst17remove_target_rowEm"]
pub unsafe extern "C-unwind" fn lnklst_remove_target_row(this: *mut u8, link_ndx: usize) {
    // ObjKey k = get(link_ndx);
    let sz = lnk_size(this);
    if link_ndx >= sz {
        super::out_of_bounds(this, super::MSG_GET.as_ptr(), link_ndx, sz);
    }
    let real = virtual2real_vec(unres(this), link_ndx);
    let k = bpt::get::<KeyE>(tree(list(this)), real);
    let l = list(this);
    let tt = obj_get_target_table(obj(l), col_key(l));
    table_remove_object(table_ref_arrow(&tt), k);
}

/// `CollectionBaseImpl::is_attached()` of the inner list.
unsafe fn list_is_attached(l: *mut u8) -> bool {
    super::misc::cbi_is_attached(l, super::COLLECTION_TYPE_LIST)
}

/// `void LnkLst::remove_all_target_rows()`
#[export_name = "_ZN5realm6LnkLst22remove_all_target_rowsEv"]
pub unsafe extern "C-unwind" fn lnklst_remove_all_target_rows(this: *mut u8) {
    if list_is_attached(list(this)) {
        lnk_update_if_needed(this);
        let l = list(this);
        let t = tree(l);
        let tt = obj_get_target_table(obj(l), col_key(l));
        table_batch_erase_rows(table_ref_deref(&tt), t);
    }
}

/// `void LnkLst::to_json(std::ostream&, JSONOutputMode, FunctionRef<void(const Mixed&)>) const`
#[export_name = "_ZNK5realm6LnkLst7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub unsafe extern "C-unwind" fn lnklst_to_json(
    this: *const u8,
    out: *mut crate::to_string::Ostream,
    mode: i32,
    fn_: crate::set::FunctionRef,
) {
    super::cbi_to_json(this.add(M_LIST), out, mode, fn_)
}

/// `void LnkLst::replace_link(ObjKey, ObjKey)`
#[export_name = "_ZN5realm6LnkLst12replace_linkENS_6ObjKeyES1_"]
pub unsafe extern "C-unwind" fn lnklst_replace_link(this: *mut u8, old_val: i64, new_val: i64) {
    lnk_update_if_needed(this);
    let l = list(this);
    let t = tree(l);
    let n = bpt::find_first::<KeyE>(t, old_val);
    let repl = obj_get_replication(obj(l));
    if !repl.is_null() {
        super::repl_set(repl, l, n, KeyE::to_mixed(new_val));
    }
    bpt::set::<KeyE>(t, n, new_val);
    dict::bump_content_version(l);
    if unresolved(new_val) {
        if !unresolved(old_val) {
            set_context_flag(l, true);
        }
    } else {
        check_for_last_unresolved(t);
    }
}

// ---------------------------------------------------------------------------
// Sorted views

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVN5realm6LnkLstE"]
    static LNKLST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm17ObjCollectionBaseINS_7LstBaseEEE"]
    static OCB_LST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9TableViewE"]
    static TABLE_VIEW_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
    static DESCRIPTOR_ORDERING_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm14CollectionBaseE"]
    static COLLECTION_BASE_VTABLE: [*const u8; 0];
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm9TableView7do_syncEv"]
    fn table_view_do_sync(this: *mut u8);
    #[link_name = "_ZN5realm9TableViewD1Ev"]
    fn table_view_d1(this: *mut u8);
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn allocator_get_content_version(alloc: *mut u8) -> u64;
    #[link_name = "_ZNK5realm13ConstTableRefptEv"]
    fn const_tref_arrow(t: *const TRef) -> *mut u8;
    #[link_name = "_ZN5realm7ObjListD2Ev"]
    fn obj_list_d2(this: *mut u8);
    #[link_name = "_ZN5realm10CollectionD2Ev"]
    fn collection_d2(this: *mut u8);
    #[link_name = "_ZN5realm14SortDescriptorD1Ev"]
    fn sort_descriptor_d1(p: *mut u8);
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
}

/// `std::optional<Query>`'s engaged flag inside the TableView.
const TV_QUERY_ENGAGED: usize = 0x130;
const _: () = assert!(L::TableView_m_query == 0xa8 && L::TableView_m_limit == TV_QUERY_ENGAGED + 8);

const LNKLST_SIZE: usize = L::LnkLst_SIZE;
const OBJ_LIST_BASE: usize = 8;
const _: () = assert!(LNKLST_SIZE == 0xe8);

/// `std::make_unique<LnkLst>(const LnkLst&)`: the copy constructor. The
/// unresolved-index vector is copied, then the inner list (`CollectionBaseImpl`
/// copy, no tree: it is created on first use).
#[export_name = "_ZSt11make_uniqueIN5realm6LnkLstEJRKS1_EENSt8__detail9_MakeUniqIT_E15__single_objectEDpOT0_"]
pub unsafe extern "C-unwind" fn make_unique_lnklst_copy(ret: *mut *mut u8, other: *const u8) -> *mut *mut u8 {
    let p = operator_new(LNKLST_SIZE);
    // ObjCollectionBase<LstBase> vptrs while the members are built
    wr(p, 0, super::vt_at(&raw const OCB_LST_VTABLE, 0x10));
    wr(p, OBJ_LIST_BASE, super::vt_at(&raw const OCB_LST_VTABLE, 0x1c0));
    wr::<[u64; 3]>(p, M_UNRESOLVED, [0; 3]);
    // If the inner list's copy throws, list.o's landing pad destroys the
    // bases and frees the object (the vector's buffer is not released).
    struct Unwind(*mut u8);
    impl Drop for Unwind {
        fn drop(&mut self) {
            unsafe {
                obj_list_d2(self.0.add(OBJ_LIST_BASE));
                wr(self.0, 0, super::vt_at(&raw const COLLECTION_BASE_VTABLE, 0x10));
                collection_d2(self.0);
                operator_delete(self.0, LNKLST_SIZE);
            }
        }
    }
    let g = Unwind(p);
    let ob: *mut u8 = rd(other, M_UNRESOLVED);
    let oe: *mut u8 = rd(other, M_UNRESOLVED + 8);
    let n = oe as usize - ob as usize;
    let buf = if n == 0 {
        core::ptr::null_mut()
    } else {
        if n > 0x7fff_ffff_ffff_fff8 {
            throw_bad_array_new_length();
        }
        operator_new(n)
    };
    wr(p, M_UNRESOLVED, buf);
    wr(p, M_UNRESOLVED + 8, buf);
    wr(p, M_UNRESOLVED + 16, buf.wrapping_add(n));
    wr(p, 0, super::vt_at(&raw const LNKLST_VTABLE, 0x10));
    wr(p, OBJ_LIST_BASE, super::vt_at(&raw const LNKLST_VTABLE, 0x1d8));
    if n > 8 {
        core::ptr::copy(ob, buf, n);
    } else if n == 8 {
        *(buf as *mut u64) = *(ob as *const u64);
    }
    wr(p, M_UNRESOLVED + 8, buf.wrapping_add(n));
    super::cbi_copy_c2(p.add(M_LIST), other.add(M_LIST));
    core::mem::forget(g);
    *ret = p;
    wr::<u64>(p, M_LIST + super::TREE, 0);
    wr(p, M_LIST, super::vt_at(&raw const LST_OBJKEY_VTABLE, super::VT_MAIN));
    wr(p, M_LIST + super::AP, super::vt_at(&raw const LST_OBJKEY_VTABLE, super::VT_AP));
    ret
}

extern "C" {
    #[link_name = "_ZTVN5realm3LstINS_6ObjKeyEEE"]
    static LST_OBJKEY_VTABLE: [*const u8; 0];
}

/// `TableView::TableView(LinkCollectionPtr&& collection)` (inline in
/// table_view.hpp): the target table, the collection, an empty key list and
/// the table's version.
#[export_name = "_ZN5realm9TableViewC1EOSt10unique_ptrINS_7ObjListESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn table_view_from_collection(this: *mut u8, coll: *mut *mut u8) -> *mut u8 {
    wr(this, 0, super::vt_at(&raw const TABLE_VIEW_VTABLE, 0x10));
    // collection->get_target_table() (ObjList vslot 3)
    let c = *coll;
    let f: unsafe extern "C-unwind" fn(*mut u8) -> TRef = core::mem::transmute(super::vfn(c, 0x18));
    let t = f(c);
    wr(this, L::TableView_m_table, t);
    wr::<i64>(this, L::TableView_m_source_column_key, L::ColKey_null_value);
    super::obj_default(this.add(L::TableView_m_linked_obj));
    wr(this, L::TableView_m_collection_source, c);
    *coll = core::ptr::null_mut();
    let o = this.add(L::TableView_m_descriptor_ordering);
    wr(o, 0, super::vt_at(&raw const DESCRIPTOR_ORDERING_VTABLE, 0x10));
    core::ptr::write_bytes(o.add(8), 0, 0x38);
    wr::<u8>(this, TV_QUERY_ENGAGED, 0);
    wr::<i64>(this, L::TableView_m_limit, -1);
    core::ptr::write_bytes(this.add(L::TableView_m_last_seen_versions), 0, 0x30);
    // m_key_values.create(); the race detector's flag
    wr::<u8>(this, L::TableView_m_race_detector, 0);
    wr::<u8>(this, L::TableView_m_key_values + L::KeyValues_m_attached, 1);
    let g = TvGuard(this);
    let tr = this.add(L::TableView_m_table).cast::<TRef>();
    if crate::obj::tref_bool(tr) {
        let cv = allocator_get_content_version(const_tref_arrow(tr));
        let tk = crate::obj::table_key(const_tref_arrow(tr));
        seen_versions_push(this.add(L::TableView_m_last_seen_versions), tk, cv);
    }
    core::mem::forget(g);
    this
}

struct TvGuard(*mut u8);
impl Drop for TvGuard {
    fn drop(&mut self) {
        unsafe { table_view_d1(self.0) }
    }
}

/// `m_last_seen_versions.emplace_back(TableKey, uint64_t)` (16-byte elements).
unsafe fn seen_versions_push(v: *mut u8, tk: u32, cv: u64) {
    let begin: *mut u8 = rd(v, 0);
    let end: *mut u8 = rd(v, 8);
    let cap: *mut u8 = rd(v, 16);
    if end != cap {
        wr::<u32>(end, 0, tk);
        wr::<u64>(end, 8, cv);
        wr(v, 8, end.add(16));
        return;
    }
    let n = (end as usize - begin as usize) / 16;
    const MAX: usize = 0x07ff_ffff_ffff_ffff;
    if n == MAX {
        crate::table_view::throw_length_error(b"vector::_M_realloc_append\0");
    }
    let mut len = n + core::cmp::max(n, 1);
    if len < n || len > MAX {
        len = MAX;
    }
    let nb = operator_new(len * 16);
    wr::<u32>(nb, n * 16, tk);
    wr::<u64>(nb, n * 16 + 8, cv);
    for i in 0..n {
        wr::<u32>(nb, i * 16, rd::<u32>(begin, i * 16));
        wr::<u64>(nb, i * 16 + 8, rd::<u64>(begin, i * 16 + 8));
    }
    if !begin.is_null() {
        operator_delete(begin, cap as usize - begin as usize);
    }
    wr(v, 0, nb);
    wr(v, 8, nb.add((n + 1) * 16));
    wr(v, 16, nb.add(len * 16));
}

/// `TableView LnkLst::get_sorted_view(SortDescriptor order) const`:
/// `TableView tv(clone_linklist()); tv.do_sync(); tv.sort(std::move(order));`
/// (`std::move` copies: SortDescriptor declares its destructor).
unsafe fn sorted_view(ret: *mut u8, this: *mut u8, order: *const u8) -> *mut u8 {
    lnk_update_if_needed(this);
    let mut up: *mut u8 = core::ptr::null_mut();
    make_unique_lnklst_copy(&mut up, this);
    // unique_ptr<LnkLst> -> unique_ptr<ObjList>
    let mut ol = if up.is_null() { up } else { up.add(OBJ_LIST_BASE) };
    struct Uptr(*mut *mut u8);
    impl Drop for Uptr {
        fn drop(&mut self) {
            unsafe {
                let p = *self.0;
                if !p.is_null() {
                    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(super::vfn(p, 8));
                    f(p)
                }
            }
        }
    }
    {
        let _u = Uptr(&mut ol);
        table_view_from_collection(ret, &mut ol);
    }
    let g = TvGuard(ret);
    table_view_do_sync(ret);
    {
        struct Sd([u64; L::SortDescriptor_SIZE / 8]);
        impl Drop for Sd {
            fn drop(&mut self) {
                unsafe { sort_descriptor_d1(self.0.as_mut_ptr().cast()) }
            }
        }
        let mut tmp = core::mem::MaybeUninit::<Sd>::uninit();
        crate::sort_descriptor::sort_descriptor_copy_c1(tmp.as_mut_ptr().cast(), order);
        let mut tmp = tmp.assume_init();
        crate::table_view::table_view_sort(ret, tmp.0.as_mut_ptr().cast());
        drop(tmp);
    }
    core::mem::forget(g);
    ret
}

#[export_name = "_ZNK5realm6LnkLst15get_sorted_viewENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn lnklst_get_sorted_view(ret: *mut u8, this: *mut u8, order: *mut u8) -> *mut u8 {
    sorted_view(ret, this, order)
}

/// `TableView LnkLst::get_sorted_view(ColKey column_key, bool ascending) const`
#[export_name = "_ZNK5realm6LnkLst15get_sorted_viewENS_6ColKeyEb"]
pub unsafe extern "C-unwind" fn lnklst_get_sorted_view_col(ret: *mut u8, this: *mut u8, col: i64, ascending: u32) -> *mut u8 {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    crate::table_view::with_sort_descriptor_col(col, ascending, |sd| {
        sorted_view(ret, this, sd);
    });
    ret
}
