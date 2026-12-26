//! `object-store/impl/deep_change_checker.cpp`: `DeepChangeChecker` (does an
//! object, or anything it links to within four steps, carry a change?), its
//! key-path variants `CollectionKeyPathChangeChecker` and
//! `ObjectKeyPathChangeChecker`, and `find_related_tables` (the tables a
//! notifier must watch).
//!
//! The vectors and hash tables are libstdc++'s, so the heap sees the same
//! allocations in the same order: one-element `vector<ColKey>` temporaries,
//! the `not_modified` cache's map and sets, and `find_related_tables`'s
//! per-table `LinkInfo` vector and work list.

use super::collection_notifier::NotModifiedMap;
use super::hashtable as ht;
use super::index_set::RawVec;
use super::object_changeset::{insertions_contains, modifications_contains, VecColKey};
use super::object_notifier::TablesMap;
use crate::abi::array::ArrayPtr;
use crate::abi::layout as L;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::M;
use crate::cxx::{operator_delete, operator_new};
use crate::obj::{table_get_object, Obj, TRef};
use crate::collection_parent::elem::Elem;
use core::ptr::null_mut;

// ---- layouts -----------------------------------------------------------------

/// `TransactionChangeInfo::tables`
const TCI_TABLES: usize = 0x18;
/// The `ObjectChangeSet` inside a `TablesMap` node.
const NODE_CHANGES: usize = 0x10;
/// The `unordered_set<ObjKey>` inside a `NotModifiedMap` node.
const NODE_SET: usize = 0x10;

const COL_LIST: i64 = 1 << 27;
const COL_DICTIONARY: i64 = 1 << 28;
const COL_SET: i64 = 1 << 29;
const COL_COLLECTION: i64 = COL_LIST | COL_DICTIONARY | COL_SET;
const CT_MIXED: i64 = 6;
const CT_LINK: i64 = 0xc;
const CT_BACKLINK: i64 = 0xe;
/// Mixed, Link, BackLink and TypedLink: the column types worth following.
const LINK_TYPES_MASK: u64 = 0x15040;
/// `Mixed::m_type` of a `Link` and of a `TypedLink` (`DataType + 1`).
const MIXED_LINK: u32 = 13;
const MIXED_TYPED_LINK: u32 = 17;
const NULL_KEY: i64 = -1;
const NULL_COL: i64 = L::ColKey_null_value;

/// `std::pair<TableKey, ColKey>`: one step of a key path.
#[repr(C)]
#[derive(Clone, Copy)]
struct KpElem {
    table: u32,
    _pad: u32,
    col: i64,
}
const _: () = assert!(core::mem::size_of::<KpElem>() == 16);
type KeyPath = RawVec<KpElem>;
type KeyPathArray = RawVec<KeyPath>;

/// `DeepChangeChecker::RelatedTable`
#[repr(C)]
struct Related {
    table_key: u32,
    _pad: u32,
    links: RawVec<i64>,
}
const _: () = assert!(core::mem::size_of::<Related>() == 32);

/// `DeepChangeChecker::Path` (the bool is left unwritten by the constructor).
#[repr(C)]
struct Path {
    obj_key: i64,
    col_key: i64,
    depth_exceeded: u8,
    _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<Path>() == 24);
const MAX_DEPTH: usize = 4;

/// `DeepChangeChecker` (and the key-path checkers, which add nothing).
#[repr(C)]
struct Dcc {
    info: *const u8,
    root_table: *const u8,
    key_path_array: *const KeyPathArray,
    root_object_changes: *mut u8,
    filtered_columns_in_root_table: RawVec<i64>,
    filtered_columns: RawVec<i64>,
    related_tables: *const RawVec<Related>,
    not_modified: [u64; ht::TABLE_SIZE / 8],
    current_path: [Path; MAX_DEPTH],
}
const _: () = assert!(core::mem::size_of::<Dcc>() == 0xf0);
const _: () = assert!(core::mem::offset_of!(Dcc, filtered_columns_in_root_table) == 0x20);
const _: () = assert!(core::mem::offset_of!(Dcc, related_tables) == 0x50);
const _: () = assert!(core::mem::offset_of!(Dcc, not_modified) == 0x58);
const _: () = assert!(core::mem::offset_of!(Dcc, current_path) == 0x90);

/// `find_related_tables`'s `LinkInfo`
#[repr(C)]
struct LinkInfo {
    forward_links: RawVec<i64>,
    forward_tables: RawVec<u32>,
    backlink_tables: RawVec<u32>,
    processed_table: bool,
    _pad: [u8; 7],
}
const _: () = assert!(core::mem::size_of::<LinkInfo>() == 80);

/// `Dictionary::Iterator`: the cached pair, the dictionary, the index.
#[repr(C)]
struct DictIter {
    val: [u64; 6],
    list: *const u8,
    ndx: usize,
}
const _: () = assert!(core::mem::size_of::<DictIter>() == 0x40);

// ---- out-of-line calls ---------------------------------------------------------

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(t: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Table15get_link_targetENS_6ColKeyE"]
    fn table_get_link_target(t: *const u8, col: i64) -> TRef;
    #[link_name = "_ZNK5realm5Table18get_opposite_tableENS_6ColKeyE"]
    fn table_get_opposite_table(t: *const u8, col: i64) -> TRef;
    #[link_name = "_ZNK5realm5Table19get_opposite_columnENS_6ColKeyE"]
    fn table_get_opposite_column(t: *const u8, col: i64) -> i64;
    #[link_name = "_ZNK5realm5Table22get_opposite_table_keyENS_6ColKeyE"]
    fn table_get_opposite_table_key(t: *const u8, col: i64) -> u32;
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TRef) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn table_ref_deref(r: *const TRef) -> *mut u8;
    #[link_name = "_ZNK5realm13ConstTableRefdeEv"]
    fn const_table_ref_deref(r: *const TRef) -> *const u8;

    #[link_name = "_ZNK5realm3Obj3getINS_6ObjKeyEEET_NS_6ColKeyE"]
    fn obj_get_objkey(obj: *const Obj, col: i64) -> i64;
    #[link_name = "_ZNK5realm3Obj3getINS_5MixedEEET_NS_6ColKeyE"]
    fn obj_get_mixed(ret: *mut M, obj: *const Obj, col: i64) -> *mut M;
    #[link_name = "_ZNK5realm3Obj7get_anyENS_6ColKeyE"]
    fn obj_get_any(ret: *mut M, obj: *const Obj, col: i64) -> *mut M;
    #[link_name = "_ZNK5realm3Obj14get_dictionaryENS_6ColKeyE"]
    fn obj_get_dictionary(ret: *mut u8, obj: *const Obj, col: i64) -> *mut u8;
    #[link_name = "_ZNK5realm3Obj9get_allocEv"]
    fn obj_get_alloc(obj: *const Obj) -> *mut u8;
    #[link_name = "_ZN5realm3Obj8Internal7get_refERKS0_NS_6ColKeyE"]
    fn obj_internal_get_ref(obj: *const Obj, col: i64) -> usize;
    #[link_name = "_ZNK5realm3Obj18get_backlink_countERKNS_5TableENS_6ColKeyE"]
    fn obj_get_backlink_count(obj: *const Obj, origin: *const u8, col: i64) -> usize;
    #[link_name = "_ZNK5realm3Obj12get_backlinkERKNS_5TableENS_6ColKeyEm"]
    fn obj_get_backlink(obj: *const Obj, origin: *const u8, col: i64, ndx: usize) -> i64;

    #[link_name = "_ZN5realm13BPlusTreeBase13init_from_refEm"]
    fn bptree_init_from_ref(tree: *mut u8, r#ref: usize);
    #[link_name = "_ZNK5realm9BPlusTreeINS_6ObjKeyEE3getEm"]
    fn bptree_objkey_get(tree: *mut u8, ndx: usize) -> i64;

    #[link_name = "_ZNK5realm10Dictionary5beginEv"]
    fn dictionary_begin(ret: *mut DictIter, d: *const u8) -> *mut DictIter;
    #[link_name = "_ZNK5realm10Dictionary3endEv"]
    fn dictionary_end(ret: *mut DictIter, d: *const u8) -> *mut DictIter;
    #[link_name = "_ZNK5realm10Dictionary8get_pairEm"]
    fn dictionary_get_pair(ret: *mut [M; 2], d: *const u8, ndx: usize) -> *mut [M; 2];
    #[link_name = "_ZNK5realm10Dictionary16update_if_neededEv"]
    fn dictionary_update_if_needed(d: *const u8) -> i32;
    #[link_name = "_ZN5realm10DictionaryD1Ev"]
    fn dictionary_d1(d: *mut u8);

    #[link_name = "_ZNK5realm3SetINS_5MixedEE16update_if_neededEv"]
    fn set_mixed_update_if_needed(s: *const u8) -> i32;
    #[link_name = "_ZNK5realm3SetINS_5MixedEE3getEm"]
    fn set_mixed_get(ret: *mut M, s: *const u8, ndx: usize) -> *mut M;

    #[link_name = "_ZNK5realm5Group4sizeEv"]
    fn group_size(g: *const u8) -> usize;
}

static DEEP_CHANGE_CHECKER_CPP: &[u8] =
    concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/impl/deep_change_checker.cpp\0").as_bytes();

/// `REALM_UNREACHABLE()` at `line`.
#[cold]
unsafe fn unreachable(line: i64) -> ! {
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), DEEP_CHANGE_CHECKER_CPP.as_ptr(), line, &mut empty)
}

/// Runs its closure on drop (the landing pads' cleanups).
struct OnDrop<F: FnMut()>(Option<F>);
impl<F: FnMut()> OnDrop<F> {
    fn run(mut self) {
        if let Some(mut f) = self.0.take() {
            f()
        }
    }
}
impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        if let Some(mut f) = self.0.take() {
            f()
        }
    }
}

/// A `BPlusTree<T>` on the stack (it points into itself, so it never
/// moves); its virtual destructor runs on drop.
#[repr(C, align(8))]
struct StackTree {
    buf: [u64; 0x500 / 8],
}
impl StackTree {
    /// `BPlusTree<E>(alloc)` in `self`, which must not move afterwards.
    unsafe fn construct<E: Elem>(&mut self, alloc: *mut u8) {
        const { assert!(E::TREE_SIZE <= 0x500) };
        crate::collection_parent::set_t::construct_tree::<E>(self.p(), alloc);
    }
    fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for StackTree {
    fn drop(&mut self) {
        unsafe {
            let p = self.p();
            let d1: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(**(p as *const *const *const u8));
            d1(p)
        }
    }
}

#[inline]
unsafe fn table_key(t: *const u8) -> u32 {
    *(t.add(L::Table_m_key) as *const u32)
}
#[inline]
fn col_type(col: i64) -> i64 {
    (col >> 16) & 0x3f
}
#[inline]
unsafe fn tci_find(info: *const u8, key: u32) -> *mut u8 {
    ht::find::<TablesMap>(info.add(TCI_TABLES), key as u64)
}
#[inline]
fn as_filter(v: *const RawVec<i64>) -> *const VecColKey {
    v.cast()
}
/// `std::vector<ColKey>{col}`: an exact one-element buffer.
unsafe fn vec_one(col: i64) -> RawVec<i64> {
    let b = operator_new(8) as *mut i64;
    b.write(col);
    RawVec { b, e: b.add(1), c: b.add(1) }
}
#[inline]
unsafe fn len<T>(v: *const RawVec<T>) -> usize {
    (*v).len()
}

// ---- DeepChangeChecker -----------------------------------------------------------

/// `DeepChangeChecker(info, root_table, related_tables, key_path_array,
/// all_callbacks_filtered)`
unsafe fn construct(this: *mut Dcc, info: *const u8, table: *const u8, related: *const u8, kpa: *const u8, all_filtered: u32) {
    let kpa = kpa as *const KeyPathArray;
    let changes = tci_find(info, table_key(table));
    (*this).info = info;
    (*this).root_table = table;
    (*this).key_path_array = kpa;
    (*this).root_object_changes = if changes.is_null() { null_mut() } else { changes.add(NODE_CHANGES) };
    (&raw mut (*this).filtered_columns_in_root_table).write(RawVec::null());
    (&raw mut (*this).filtered_columns).write(RawVec::null());
    (*this).related_tables = related as *const RawVec<Related>;
    ht::init((&raw mut (*this).not_modified).cast());
    for i in 0..MAX_DEPTH {
        let p = (&raw mut (*this).current_path[i]).cast::<i64>();
        p.write(NULL_KEY);
        p.add(1).write(NULL_COL);
    }
    if all_filtered as u8 == 0 {
        return;
    }
    // The members built so far are destroyed if a push throws.
    let guard = OnDrop(Some(|| {
        ht::destroy::<NotModifiedMap>((&raw mut (*this).not_modified).cast());
        (*this).filtered_columns.dealloc();
        (*this).filtered_columns_in_root_table.dealloc();
    }));
    let (mut kp, kp_end) = ((*kpa).b, (*kpa).e);
    while kp != kp_end {
        if !(*kp).is_empty() {
            (*this).filtered_columns_in_root_table.push((*(*kp).b).col);
        }
        let (mut e, end) = ((*kp).b, (*kp).e);
        while e != end {
            (*this).filtered_columns.push((*e).col);
            e = e.add(1);
        }
        kp = kp.add(1);
    }
    core::mem::forget(guard);
}

/// `bool DeepChangeChecker::operator()(ObjKey key)`
unsafe fn call(this: *mut Dcc, key: i64) -> bool {
    let changes = (*this).root_object_changes;
    if !changes.is_null() && modifications_contains(changes, key as u64, as_filter(&(*this).filtered_columns_in_root_table)) {
        return true;
    }
    if key < NULL_KEY {
        return false;
    }
    check_row(this, (*this).root_table, key, &(*this).filtered_columns, 0)
}

unsafe fn init_obj_key_set(n: *mut u8) {
    ht::init(n.add(NODE_SET));
}

/// `bool check_row(Table const&, ObjKey, const vector<ColKey>& filtered, size_t depth)`
unsafe fn check_row(this: *mut Dcc, table: *const u8, key: i64, filtered: *const RawVec<i64>, depth: usize) -> bool {
    let tk = table_key(table);
    if depth > 0 {
        let n = tci_find((*this).info, tk);
        if !n.is_null() && modifications_contains(n.add(NODE_CHANGES), key as u64, as_filter(filtered)) {
            return true;
        }
    }
    if depth + 1 == MAX_DEPTH {
        for p in (*this).current_path.iter_mut() {
            p.depth_exceeded = 1;
        }
        return false;
    }
    let node = ht::map_index::<NotModifiedMap>((&raw mut (*this).not_modified).cast(), tk as u64, init_obj_key_set);
    let not_modified = node.add(NODE_SET);
    if !ht::find::<ht::Set>(not_modified, key as u64).is_null() {
        return false;
    }
    let ret = check_outgoing_links(this, table, key, filtered, depth);
    if !ret && (depth == 0 || (*this).current_path[depth - 1].depth_exceeded == 0) {
        ht::set_insert(not_modified, key as u64);
    }
    ret
}

/// `bool check_outgoing_links(Table const&, ObjKey, const vector<ColKey>&, size_t depth)`
unsafe fn check_outgoing_links(this: *mut Dcc, table: *const u8, obj_key: i64, filtered: *const RawVec<i64>, depth: usize) -> bool {
    let tk = table_key(table);
    let related = (*this).related_tables;
    let (mut it, end) = ((*related).b as *const Related, (*related).e as *const Related);
    while it != end && (*it).table_key != tk {
        it = it.add(1);
    }
    if it == end || (*it).links.is_empty() {
        return false;
    }
    let obj = table_get_object(table, obj_key);
    let (mut c, end) = ((*it).links.b as *const i64, (*it).links.e as *const i64);
    while c != end {
        if linked_object_changed(this, table, &obj, obj_key, *c, filtered, depth) {
            return true;
        }
        c = c.add(1);
    }
    false
}

/// `check_outgoing_links`'s `linked_object_changed` lambda (with
/// `already_checking` inlined).
unsafe fn linked_object_changed(
    this: *mut Dcc,
    table: *const u8,
    obj: *const Obj,
    obj_key: i64,
    col: i64,
    filtered: *const RawVec<i64>,
    depth: usize,
) -> bool {
    let path = &mut (*this).current_path;
    if let Some(m) = (0..depth).find(|&i| path[i].obj_key == obj_key && path[i].col_key == col) {
        for p in &mut path[m..depth] {
            p.depth_exceeded = 1;
        }
        return false;
    }
    path[depth].obj_key = obj_key;
    path[depth].col_key = col;
    path[depth].depth_exceeded = 0;

    if col & COL_COLLECTION != 0 {
        return do_check_for_collection_modifications(this, obj, col, filtered, depth);
    }
    if col_type(col) == CT_MIXED {
        let mut no_cached = TRef::NULL;
        let mut value = M::NULL;
        obj_get_mixed(&mut value, obj, col);
        return do_check_mixed_for_link(this, table_get_parent_group(table), &mut no_cached, value, filtered, depth);
    }
    let dst_table = table_get_link_target(table, col);
    let dst_key = obj_get_objkey(obj, col);
    if dst_key == NULL_KEY {
        return false;
    }
    check_row(this, const_table_ref_deref(&dst_table), dst_key, filtered, depth + 1)
}

/// `bool do_check_mixed_for_link(Group&, TableRef& cached, Mixed, const vector<ColKey>&, size_t)`
unsafe fn do_check_mixed_for_link(
    this: *mut Dcc,
    group: *mut u8,
    cached: *mut TRef,
    value: M,
    filtered: *const RawVec<i64>,
    depth: usize,
) -> bool {
    if value.m_type != MIXED_TYPED_LINK {
        return false;
    }
    let key = value.w[0] as i64;
    if key < NULL_KEY {
        return false;
    }
    let tk = value.w[1] as u32;
    if !crate::table_ref::const_table_ref_bool(cached.cast()) || table_key(table_ref_arrow(cached)) != tk {
        let t = crate::transaction::group_get_table(group, tk);
        *cached = TRef { table: t.table, version: t.version };
    }
    check_row(this, table_ref_deref(cached), key, filtered, depth + 1)
}

/// `bool do_check_for_collection_modifications(const Obj&, ColKey, const vector<ColKey>&, size_t)`
unsafe fn do_check_for_collection_modifications(
    this: *mut Dcc,
    obj: *const Obj,
    col: i64,
    filtered: *const RawVec<i64>,
    depth: usize,
) -> bool {
    let r = obj_internal_get_ref(obj, col);
    if r == 0 {
        return false;
    }
    if col & (COL_LIST | COL_SET) != 0 {
        match col_type(col) {
            CT_LINK => return check_collection_objkey(this, r, obj, col, filtered, depth),
            CT_MIXED => return check_collection_mixed(this, r, obj, filtered, depth),
            _ => {}
        }
    }
    if col & COL_DICTIONARY != 0 {
        let mut dict = [0u64; L::Dictionary_SIZE / 8];
        let d = dict.as_mut_ptr().cast::<u8>();
        obj_get_dictionary(d, obj, col);
        let guard = OnDrop(Some(|| dictionary_d1(d)));
        let mut cached = TRef::NULL;
        let owner_table = (*obj).table;
        let group = table_get_parent_group(table_ref_arrow(&owner_table));
        let mut end = core::mem::MaybeUninit::<DictIter>::uninit();
        dictionary_end(end.as_mut_ptr(), d);
        let mut begin = core::mem::MaybeUninit::<DictIter>::uninit();
        dictionary_begin(begin.as_mut_ptr(), d);
        let (b, e) = ((*begin.as_ptr()).ndx, (*end.as_ptr()).ndx);
        let list = (*begin.as_ptr()).list;
        let mut found = false;
        let mut i = b;
        while i != e {
            let mut pair = [M::NULL; 2];
            dictionary_get_pair(&mut pair, list, i);
            if do_check_mixed_for_link(this, group, &mut cached, pair[1], filtered, depth) {
                found = true;
                break;
            }
            i += 1;
        }
        guard.run();
        return found;
    }
    unreachable(242)
}

/// `bool check_collection<ObjKey>(ref_type, const Obj&, ColKey, const vector<ColKey>&, size_t)`
unsafe fn check_collection_objkey(
    this: *mut Dcc,
    r: usize,
    obj: *const Obj,
    col: i64,
    filtered: *const RawVec<i64>,
    depth: usize,
) -> bool {
    let alloc = obj_get_alloc(obj);
    let mut tree = StackTree { buf: [0; 0x500 / 8] };
    tree.construct::<crate::lst::key::KeyE>(alloc);
    bptree_init_from_ref(tree.p(), r);
    let size: usize = *(tree.p().add(L::BPlusTreeBase_m_size) as *const usize);
    if size == 0 {
        return false;
    }
    let owner_table = (*obj).table;
    let target = table_get_link_target(table_ref_arrow(&owner_table), col);
    for i in 0..size {
        let key = bptree_objkey_get(tree.p(), i);
        if key >= 0 && check_row(this, table_ref_deref(&target), key, filtered, depth + 1) {
            return true;
        }
    }
    false
}

/// `bool check_collection<Mixed>(...)` (inline in the oracle)
unsafe fn check_collection_mixed(this: *mut Dcc, r: usize, obj: *const Obj, filtered: *const RawVec<i64>, depth: usize) -> bool {
    let alloc = obj_get_alloc(obj);
    let mut tree = StackTree { buf: [0; 0x500 / 8] };
    tree.construct::<MixE>(alloc);
    bptree_init_from_ref(tree.p(), r);
    let size: usize = *(tree.p().add(L::BPlusTreeBase_m_size) as *const usize);
    if size == 0 {
        return false;
    }
    let mut cached = TRef::NULL;
    let owner_table = (*obj).table;
    let group = table_get_parent_group(table_ref_arrow(&owner_table));
    for i in 0..size {
        let v = crate::bpt::get::<MixE>(tree.p(), i);
        if do_check_mixed_for_link(this, group, &mut cached, v, filtered, depth) {
            return true;
        }
    }
    false
}

// ---- CollectionKeyPathChangeChecker / ObjectKeyPathChangeChecker --------------------

/// `void find_changed_columns(vector<ColKey>& changed, const KeyPath&, size_t depth,
/// const Table&, const ObjKey&)`
unsafe fn find_changed_columns(
    this: *mut Dcc,
    changed: *mut RawVec<i64>,
    kp: *const KeyPath,
    depth: usize,
    table: *const u8,
    key: *const i64,
) {
    if depth >= len(kp) {
        return;
    }
    let step = *(*kp).b.add(depth);
    let col = step.col;
    let n = tci_find((*this).info, step.table);
    if !n.is_null() {
        let changes = n.add(NODE_CHANGES);
        let mut tmp = vec_one(col);
        let tp: *mut RawVec<i64> = &mut tmp;
        let hit = {
            let g = OnDrop(Some(|| (*tp).dealloc()));
            let hit = modifications_contains(changes, *key as u64, as_filter(tp))
                || insertions_contains(changes, *key as u64);
            g.run();
            hit
        };
        if hit {
            (*changed).push((*(*kp).b).col);
            return;
        }
    }
    let t = col_type(col);
    if (LINK_TYPES_MASK >> t) & 1 == 0 {
        return;
    }
    let depth = depth + 1;
    let obj = table_get_object(table, *key);
    let check_mixed = |v: M| {
        if (v.m_type == MIXED_LINK || v.m_type == MIXED_TYPED_LINK) && v.w[0] as i64 >= NULL_KEY {
            let k = v.w[0] as i64;
            let group = table_get_parent_group(table);
            let t = crate::transaction::group_get_table(group, v.w[1] as u32);
            let target = TRef { table: t.table, version: t.version };
            find_changed_columns(this, changed, kp, depth, table_ref_deref(&target), &k);
        }
    };

    if col & COL_LIST != 0 {
        if t == CT_MIXED {
            crate::link_translator::with_lst_mixed(&raw const obj as *const u8, col, |p| {
                let mut i = 0;
                while i < crate::lst::mixed::size(p) {
                    let mut v = M::NULL;
                    crate::lst::mixed::get_any(&mut v, p, i);
                    check_mixed(v);
                    i += 1;
                }
            });
        } else {
            crate::link_translator::with_lnklst(&raw const obj as *const u8, col, |p| {
                let target = table_get_link_target(table, col);
                let mut i = 0;
                while i < crate::lst::links::lnk_size(p) {
                    let k = crate::lst::links::lnk_get(p, i);
                    find_changed_columns(this, changed, kp, depth, const_table_ref_deref(&target), &k);
                    i += 1;
                }
            });
        }
    } else if col & COL_SET != 0 {
        if t == CT_MIXED {
            crate::link_translator::with_set_mixed(&raw const obj as *const u8, col, |p| {
                if set_mixed_update_if_needed(p) != 0 {
                    let n = crate::set::tree_size(crate::set::m_tree(p));
                    for i in 0..n {
                        let mut v = M::NULL;
                        set_mixed_get(&mut v, p, i);
                        check_mixed(v);
                    }
                }
            });
        } else {
            crate::link_translator::with_lnkset(&raw const obj as *const u8, col, |p| {
                let target = table_get_link_target(table, col);
                let n = super::set::ls_size(p);
                for i in 0..n {
                    let k = super::set::ls_get(p, i);
                    find_changed_columns(this, changed, kp, depth, const_table_ref_deref(&target), &k);
                }
            });
        }
    } else if col & COL_DICTIONARY != 0 {
        let mut dict = [0u64; L::Dictionary_SIZE / 8];
        let d = dict.as_mut_ptr().cast::<u8>();
        obj_get_dictionary(d, &obj, col);
        let guard = OnDrop(Some(|| dictionary_d1(d)));
        // Dictionary::for_all_values(check_mixed)
        if dictionary_update_if_needed(d) != 0 {
            let alloc = crate::dictionary::alloc(d);
    let mut tree = StackTree { buf: [0; 0x500 / 8] };
    tree.construct::<MixE>(alloc);
            let top = *(d.add(L::Dictionary_m_dictionary_top) as *const *mut u8);
            bptree_init_from_ref(tree.p(), ArrayPtr(top).get_as_ref(1));
            crate::bpt::for_each::<MixE>(tree.p(), &mut |v, _| check_mixed(v));
        }
        guard.run();
    } else if t == CT_MIXED {
        let mut v = M::NULL;
        obj_get_any(&mut v, &obj, col);
        check_mixed(v);
    } else if t == CT_LINK {
        let k = obj_get_objkey(&obj, col);
        if k < 0 {
            return;
        }
        let target = table_get_link_target(table, col);
        find_changed_columns(this, changed, kp, depth, const_table_ref_deref(&target), &k);
    } else if t == CT_BACKLINK {
        let origin = table_get_opposite_table(table, col);
        let origin_col = table_get_opposite_column(table, col);
        let count = obj_get_backlink_count(&obj, table_ref_deref(&origin), origin_col);
        for i in 0..count {
            let k = obj_get_backlink(&obj, table_ref_deref(&origin), origin_col, i);
            if depth == len(kp) {
                let info = (*this).info;
                let n = tci_find(info, table_key(table_ref_arrow(&origin)));
                if !n.is_null() {
                    let changes = n.add(NODE_CHANGES);
                    let mut tmp = vec_one(origin_col);
                    let tp: *mut RawVec<i64> = &mut tmp;
                    let g = OnDrop(Some(|| (*tp).dealloc()));
                    let hit = modifications_contains(changes, k as u64, as_filter(tp))
                        || insertions_contains(changes, k as u64);
                    g.run();
                    if hit {
                        (*changed).push((*(*kp).b).col);
                    }
                }
            } else {
                find_changed_columns(this, changed, kp, depth, table_ref_deref(&origin), &k);
            }
        }
    } else {
        unreachable(522)
    }
}

/// `bool CollectionKeyPathChangeChecker::operator()(ObjKey)`
unsafe fn ckpcc_call(this: *mut Dcc, key: i64) -> bool {
    let mut changed = RawVec::<i64>::null();
    if key < NULL_KEY {
        return false;
    }
    let cp: *mut RawVec<i64> = &mut changed;
    let g = OnDrop(Some(|| (*cp).dealloc()));
    let kpa = (*this).key_path_array;
    let (mut kp, end) = ((*kpa).b as *const KeyPath, (*kpa).e as *const KeyPath);
    while kp != end {
        find_changed_columns(this, cp, kp, 0, (*this).root_table, &key);
        kp = kp.add(1);
    }
    let ret = !(*cp).is_empty();
    g.run();
    ret
}

/// `std::vector<ColKey> ObjectKeyPathChangeChecker::operator()(ObjKey)`
unsafe fn okpcc_call(ret: *mut RawVec<i64>, this: *mut Dcc, key: i64) -> *mut RawVec<i64> {
    ret.write(RawVec::null());
    let g = OnDrop(Some(|| (*ret).dealloc()));
    let kpa = (*this).key_path_array;
    let (mut kp, end) = ((*kpa).b as *const KeyPath, (*kpa).e as *const KeyPath);
    while kp != end {
        find_changed_columns(this, ret, kp, 0, (*this).root_table, &key);
        kp = kp.add(1);
    }
    core::mem::forget(g);
    ret
}

// ---- find_related_tables -----------------------------------------------------------

/// `vector<T>::insert(end(), first, last)` for 4-byte keys
/// (`_M_range_insert`): in place when it fits, else `size + max(size, n)`.
unsafe fn append_range(v: &mut RawVec<u32>, first: *const u32, last: *const u32) {
    if first == last {
        return;
    }
    let n = last.offset_from(first) as usize;
    let room = v.c.offset_from(v.e) as usize;
    if room >= n {
        core::ptr::copy_nonoverlapping(first, v.e, n);
        v.e = v.e.add(n);
        return;
    }
    let size = v.len();
    const MAX: usize = isize::MAX as usize / 4;
    if MAX - size < n {
        crate::query_engine::throw_length_error(b"vector::_M_range_insert\0".as_ptr());
    }
    let mut cap = size + size.max(n);
    if cap < size || cap > MAX {
        cap = MAX;
    }
    let nb = operator_new(cap * 4) as *mut u32;
    core::ptr::copy_nonoverlapping(v.b, nb, size);
    core::ptr::copy_nonoverlapping(first, nb.add(size), n);
    if !v.b.is_null() {
        operator_delete(v.b.cast(), v.c as usize - v.b as usize);
    }
    v.b = nb;
    v.e = nb.add(size + n);
    v.c = nb.add(cap);
}

/// `sort_and_unique(v)`: `std::sort`, then `erase(unique(...), end())`.
unsafe fn sort_and_unique<T: Ord + Copy>(v: &mut RawVec<T>) {
    if v.b == v.e {
        return;
    }
    let s = core::slice::from_raw_parts_mut(v.b, v.len());
    s.sort_unstable();
    let mut w = 0;
    for r in 0..s.len() {
        if r == 0 || s[r] != s[w - 1] {
            s[w] = s[r];
            w += 1;
        }
    }
    v.e = v.b.add(w);
}

/// `void DeepChangeChecker::find_related_tables(vector<RelatedTable>&, Table const&,
/// const KeyPathArray&)`
unsafe fn find_related_tables(out: *mut RawVec<Related>, table: *const u8, kpa: *const KeyPathArray) {
    // any_of(..., [&](auto key_path) { return key_path.size() > 0; }): the
    // lambda takes each key path by value, so the first non-empty one is
    // copied (and freed).
    let mut has_key_paths = false;
    {
        let (mut kp, end) = ((*kpa).b as *const KeyPath, (*kpa).e as *const KeyPath);
        while kp != end {
            let bytes = (*kp).e as usize - (*kp).b as usize;
            if bytes != 0 {
                // black_box: LLVM would otherwise drop the unused new/delete pair.
                let copy = core::hint::black_box(operator_new(bytes));
                core::ptr::copy_nonoverlapping((*kp).b as *const u8, copy, bytes);
                operator_delete(copy, bytes);
                has_key_paths = true;
                break;
            }
            kp = kp.add(1);
        }
    }

    let group = table_get_parent_group(table);
    let mut mapping = RawVec::<LinkInfo>::null();
    let mut tables_to_check = RawVec::<u32>::null();
    let mp: *mut RawVec<LinkInfo> = &mut mapping;
    let tp: *mut RawVec<u32> = &mut tables_to_check;
    let cleanup = OnDrop(Some(move || {
        (*tp).dealloc();
        let mut p = (*mp).b;
        while p != (*mp).e {
            (*p).backlink_tables.dealloc();
            (*p).forward_tables.dealloc();
            (*p).forward_links.dealloc();
            p = p.add(1);
        }
        (*mp).dealloc();
    }));
    super::sectioned_results::default_append(mp, group_size(group));
    let get_mapping = move |key: u32| -> *mut LinkInfo {
        let ndx = (key & 0xffff) as usize;
        let n = (*mp).len();
        if ndx >= n {
            super::sectioned_results::default_append(mp, ndx + 1 - n);
        }
        (*mp).b.add(ndx)
    };

    crate::transaction::for_each_table_key(group, |tk| {
        let cur = crate::transaction::group_get_table(group, tk).table as *const u8;
        let backlinks = if has_key_paths { get_mapping(tk) } else { null_mut() };
        crate::obj::for_each_backlink_column(cur, |backlink_col| {
            let origin_table_key = table_get_opposite_table_key(cur, backlink_col);
            let origin_link_col = table_get_opposite_column(cur, backlink_col);
            let links = get_mapping(origin_table_key);
            (*links).forward_links.push(origin_link_col);
            (*links).forward_tables.push(tk);
            let cur_key = table_key(cur);
            let mut wanted = false;
            let (mut kp, end) = ((*kpa).b as *const KeyPath, (*kpa).e as *const KeyPath);
            'outer: while kp != end {
                let (mut e, ee) = ((*kp).b as *const KpElem, (*kp).e as *const KpElem);
                while e != ee {
                    if (*e).table == cur_key && (*e).col == backlink_col {
                        wanted = true;
                        break 'outer;
                    }
                    e = e.add(1);
                }
                kp = kp.add(1);
            }
            if wanted {
                let target = table_get_link_target(cur, backlink_col);
                let k = table_key(table_ref_arrow(&target));
                (*backlinks).backlink_tables.push(k);
            }
            false
        });
    });

    let mut p = (*mp).b;
    while p != (*mp).e {
        sort_and_unique(&mut (*p).forward_links);
        sort_and_unique(&mut (*p).forward_tables);
        p = p.add(1);
    }

    {
        let b = operator_new(4) as *mut u32;
        b.write(table_key(table));
        (*tp).b = b;
        (*tp).e = b.add(1);
        (*tp).c = b.add(1);
    }
    while !(*tp).is_empty() {
        (*tp).e = (*tp).e.sub(1);
        let key = *(*tp).e;
        let info = get_mapping(key);
        if (*info).processed_table {
            continue;
        }
        (*info).processed_table = true;
        // The mapping keeps owning the links until the push succeeds, so a
        // throwing growth of `out` leaves them to the cleanup guard.
        let links = core::ptr::read(&(*info).forward_links);
        (*out).push(Related { table_key: key, _pad: 0, links });
        (&raw mut (*info).forward_links).write(RawVec::null());
        append_range(&mut *tp, (*info).forward_tables.b, (*info).forward_tables.e);
        append_range(&mut *tp, (*info).backlink_tables.b, (*info).backlink_tables.e);
    }
    cleanup.run();
}

// ---- exports ---------------------------------------------------------------------

#[export_name = "_ZN5realm5_impl17DeepChangeCheckerC2ERKNS0_21TransactionChangeInfoERKNS_5TableERKSt6vectorINS1_12RelatedTableESaIS9_EERKS8_IS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISH_EESaISJ_EEb"]
pub unsafe extern "C-unwind" fn dcc_c2(this: *mut u8, info: *const u8, table: *const u8, related: *const u8, kpa: *const u8, all_filtered: u32) {
    construct(this.cast(), info, table, related, kpa, all_filtered)
}
#[export_name = "_ZN5realm5_impl17DeepChangeCheckerC1ERKNS0_21TransactionChangeInfoERKNS_5TableERKSt6vectorINS1_12RelatedTableESaIS9_EERKS8_IS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISH_EESaISJ_EEb"]
pub unsafe extern "C-unwind" fn dcc_c1(this: *mut u8, info: *const u8, table: *const u8, related: *const u8, kpa: *const u8, all_filtered: u32) {
    construct(this.cast(), info, table, related, kpa, all_filtered)
}
#[export_name = "_ZN5realm5_impl30CollectionKeyPathChangeCheckerC2ERKNS0_21TransactionChangeInfoERKNS_5TableERKSt6vectorINS0_17DeepChangeChecker12RelatedTableESaISA_EERKS8_IS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISI_EESaISK_EEb"]
pub unsafe extern "C-unwind" fn ckpcc_c2(this: *mut u8, info: *const u8, table: *const u8, related: *const u8, kpa: *const u8, all_filtered: u32) {
    construct(this.cast(), info, table, related, kpa, all_filtered)
}
#[export_name = "_ZN5realm5_impl30CollectionKeyPathChangeCheckerC1ERKNS0_21TransactionChangeInfoERKNS_5TableERKSt6vectorINS0_17DeepChangeChecker12RelatedTableESaISA_EERKS8_IS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISI_EESaISK_EEb"]
pub unsafe extern "C-unwind" fn ckpcc_c1(this: *mut u8, info: *const u8, table: *const u8, related: *const u8, kpa: *const u8, all_filtered: u32) {
    construct(this.cast(), info, table, related, kpa, all_filtered)
}
#[export_name = "_ZN5realm5_impl26ObjectKeyPathChangeCheckerC2ERKNS0_21TransactionChangeInfoERKNS_5TableERKSt6vectorINS0_17DeepChangeChecker12RelatedTableESaISA_EERKS8_IS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISI_EESaISK_EEb"]
pub unsafe extern "C-unwind" fn okpcc_c2(this: *mut u8, info: *const u8, table: *const u8, related: *const u8, kpa: *const u8, all_filtered: u32) {
    construct(this.cast(), info, table, related, kpa, all_filtered)
}
#[export_name = "_ZN5realm5_impl26ObjectKeyPathChangeCheckerC1ERKNS0_21TransactionChangeInfoERKNS_5TableERKSt6vectorINS0_17DeepChangeChecker12RelatedTableESaISA_EERKS8_IS8_ISt4pairINS_8TableKeyENS_6ColKeyEESaISI_EESaISK_EEb"]
pub unsafe extern "C-unwind" fn okpcc_c1(this: *mut u8, info: *const u8, table: *const u8, related: *const u8, kpa: *const u8, all_filtered: u32) {
    construct(this.cast(), info, table, related, kpa, all_filtered)
}

#[export_name = "_ZN5realm5_impl17DeepChangeCheckerclENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn dcc_call(this: *mut u8, key: i64) -> bool {
    call(this.cast(), key)
}
#[export_name = "_ZN5realm5_impl30CollectionKeyPathChangeCheckerclENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn ckpcc_call_export(this: *mut u8, key: i64) -> bool {
    ckpcc_call(this.cast(), key)
}
#[export_name = "_ZN5realm5_impl26ObjectKeyPathChangeCheckerclENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn okpcc_call_export(ret: *mut u8, this: *mut u8, key: i64) -> *mut u8 {
    okpcc_call(ret.cast(), this.cast(), key).cast()
}
#[export_name = "_ZN5realm5_impl30CollectionKeyPathChangeChecker20find_changed_columnsERSt6vectorINS_6ColKeyESaIS3_EERKS2_ISt4pairINS_8TableKeyES3_ESaIS9_EEmRKNS_5TableERKNS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn find_changed_columns_export(
    this: *mut u8,
    changed: *mut u8,
    kp: *const u8,
    depth: usize,
    table: *const u8,
    key: *const i64,
) {
    find_changed_columns(this.cast(), changed.cast(), kp.cast(), depth, table, key)
}
#[export_name = "_ZN5realm5_impl17DeepChangeChecker19find_related_tablesERSt6vectorINS1_12RelatedTableESaIS3_EERKNS_5TableERKS2_IS2_ISt4pairINS_8TableKeyENS_6ColKeyEESaISD_EESaISF_EE"]
pub unsafe extern "C-unwind" fn find_related_tables_export(out: *mut u8, table: *const u8, kpa: *const u8) {
    find_related_tables(out.cast(), table, kpa.cast())
}
#[export_name = "_ZN5realm5_impl17DeepChangeChecker9check_rowERKNS_5TableENS_6ObjKeyERKSt6vectorINS_6ColKeyESaIS7_EEm"]
pub unsafe extern "C-unwind" fn check_row_export(this: *mut u8, table: *const u8, key: i64, filtered: *const u8, depth: usize) -> bool {
    check_row(this.cast(), table, key, filtered.cast(), depth)
}
#[export_name = "_ZN5realm5_impl17DeepChangeChecker20check_outgoing_linksERKNS_5TableENS_6ObjKeyERKSt6vectorINS_6ColKeyESaIS7_EEm"]
pub unsafe extern "C-unwind" fn check_outgoing_links_export(
    this: *mut u8,
    table: *const u8,
    key: i64,
    filtered: *const u8,
    depth: usize,
) -> bool {
    check_outgoing_links(this.cast(), table, key, filtered.cast(), depth)
}
#[export_name = "_ZN5realm5_impl17DeepChangeChecker23do_check_mixed_for_linkERNS_5GroupERNS_8TableRefENS_5MixedERKSt6vectorINS_6ColKeyESaIS8_EEm"]
pub(crate) unsafe extern "C-unwind" fn do_check_mixed_for_link_export(
    this: *mut u8,
    group: *mut u8,
    cached: *mut u8,
    value: M,
    filtered: *const u8,
    depth: usize,
) -> bool {
    do_check_mixed_for_link(this.cast(), group, cached.cast(), value, filtered.cast(), depth)
}
#[export_name = "_ZN5realm5_impl17DeepChangeChecker37do_check_for_collection_modificationsERKNS_3ObjENS_6ColKeyERKSt6vectorIS5_SaIS5_EEm"]
pub unsafe extern "C-unwind" fn do_check_for_collection_modifications_export(
    this: *mut u8,
    obj: *const u8,
    col: i64,
    filtered: *const u8,
    depth: usize,
) -> bool {
    do_check_for_collection_modifications(this.cast(), obj.cast(), col, filtered.cast(), depth)
}
#[export_name = "_ZN5realm5_impl17DeepChangeChecker16check_collectionINS_6ObjKeyEEEbmRKNS_3ObjENS_6ColKeyERKSt6vectorIS7_SaIS7_EEm"]
pub unsafe extern "C-unwind" fn check_collection_objkey_export(
    this: *mut u8,
    r: usize,
    obj: *const u8,
    col: i64,
    filtered: *const u8,
    depth: usize,
) -> bool {
    check_collection_objkey(this.cast(), r, obj.cast(), col, filtered.cast(), depth)
}
