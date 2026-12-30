//! `LinkMap` (query_expression.cpp and the members query_expression.o
//! emitted out of line), `LnkLst(const Obj&, ColKey)` / `LnkLst::get` and
//! the two `BPlusTree<T>(Allocator&)` constructors.
//!
//! The default/copy construction and destruction helpers live in
//! query_engine/strings.rs (StringNodeFulltext owns a LinkMap too).

use crate::lst::lnk_lst::LnkLst;
use crate::obj_list::ObjListClass;
use crate::bplustree::TreeRef;
use crate::table::Table;
use super::*;
use crate::abi::array::ArrayPtr;
use crate::cluster::leaf::{construct_at, Kind};
use crate::bpt::{with_tree, Tree};
use crate::collection_parent::elem::{MixE, StrE};
use crate::query_engine::strings::{
    link_map_copy, link_map_target_table, ECK_INDEX, ECK_SIZE, LM_KEYS, LM_LEAF, LM_LEAF_INDEX, LM_TABLES, LM_TYPES,
    LM_UNARY, PE_TYPE,
};
use crate::array_backlink::{
    get_backlink as array_backlink_get_backlink,
    get_backlink_count as array_backlink_get_backlink_count,
};
use crate::dictionary::Dictionary;
use crate::lst::key::KeyE;
use crate::obj::{
    Obj, get_t_key as obj_get_objkey,
};
use crate::obj::collections::{
    get_linkcollection_ptr as obj_get_linkcollection_ptr,
};
use crate::table::columns::get_opposite_column as table_get_opposite_column;
use crate::table_ref::{const_table_ref_bool, const_table_ref_deref};
use crate::terminate::terminate as util_terminate;
use crate::table::columns::get_opposite_table as table_get_opposite_table;

/// `PathElement::Type`
const PE_KEY: i32 = 1;
const PE_NDX: i32 = 2;
const PE_ALL: i32 = 3;

/// `m_leaf`'s alternatives (`mpark::variant` index).
const LEAF_KEY: u32 = 1;
const LEAF_INT: u32 = 2;
const LEAF_LIST: u32 = 3;
const LEAF_BACKLINK: u32 = 4;
/// `ArrayKey`, `ArrayList`, `ArrayBacklink`: the `Array` after the payload vptr.
const PAYLOAD_ARRAY: usize = 8;

const _: () = assert!(L::Obj_SIZE == 64);

static QUERY_EXPRESSION_CPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/query_expression.cpp\0").as_bytes();
static QUERY_EXPRESSION_HPP: &[u8] = concat!(env!("REALM_UPSTREAM_SRC"), "/query_expression.hpp\0").as_bytes();

/// `util::FunctionRef<bool(ObjKey)>`: the callable's address and the
/// trampoline, passed by value in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct LinkFn {
    pub(crate) obj: *mut u8,
    pub(crate) cb: unsafe extern "C-unwind" fn(*mut u8, i64) -> bool,
}
const _: () = assert!(core::mem::size_of::<LinkFn>() == 16);

#[allow(clashing_extern_declarations)]
extern "C" {
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
}

// ---------------------------------------------------------------------------
// accessors
// ---------------------------------------------------------------------------

/// # Safety
///
/// `lm` points to a live `LinkMap` that outlives `'a`, whose vector is not otherwise
/// borrowed meanwhile.
#[inline]
pub(crate) unsafe fn lm_keys<'a>(lm: *const u8) -> &'a mut CxxVec<ECK_SIZE> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        &mut *(lm.add(LM_KEYS) as *mut CxxVec<ECK_SIZE>)
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap` that outlives `'a`, whose vector is not otherwise
/// borrowed meanwhile.
#[inline]
pub(crate) unsafe fn lm_types<'a>(lm: *const u8) -> &'a mut CxxVec<4> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        &mut *(lm.add(LM_TYPES) as *mut CxxVec<4>)
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap` that outlives `'a`, whose vector is not otherwise
/// borrowed meanwhile.
#[inline]
pub(crate) unsafe fn lm_tables<'a>(lm: *const u8) -> &'a mut CxxVec<16> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        &mut *(lm.add(LM_TABLES) as *mut CxxVec<16>)
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap` with more than `i` hops.
#[inline]
pub(crate) unsafe fn lm_key(lm: *const u8, i: usize) -> *const u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_keys(lm).begin.add(i * ECK_SIZE)
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap` with more than `i` hops.
#[inline]
pub(crate) unsafe fn lm_col(lm: *const u8, i: usize) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(lm_key(lm, i), 0)
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap` with more than `i` hops.
#[inline]
pub(crate) unsafe fn lm_type(lm: *const u8, i: usize) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(lm_types(lm).begin, i * 4)
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap` with more than `i` hops.
#[inline]
pub(crate) unsafe fn lm_table(lm: *const u8, i: usize) -> *const TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_tables(lm).begin.add(i * 16).cast()
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap`.
#[inline]
pub(crate) unsafe fn lm_only_unary(lm: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<u8>(lm, LM_UNARY) != 0
    }
}
/// # Safety
///
/// `lm` points to a live `LinkMap`.
#[inline]
pub(crate) unsafe fn lm_nb_hops(lm: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        lm_keys(lm).len()
    }
}
/// `get_base_table()`: the first table, or null.
///
/// # Safety
///
/// `lm` points to a live `LinkMap`.
#[inline]
pub(crate) unsafe fn lm_base_table(lm: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if lm_tables(lm).len() == 0 {
            TableRef { table: core::ptr::null_mut(), version: 0 }
        } else {
            *lm_table(lm, 0)
        }
    }
}
/// `get_target_table()`: the last table.
///
/// # Safety
///
/// `lm` points to a live `LinkMap` with at least one table.
#[inline]
pub(crate) unsafe fn lm_target_table(lm: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *link_map_target_table(lm)
    }
}
/// # Safety
///
/// `eck` points to a live `ExtendedColumnKey`.
#[inline]
unsafe fn pe_type(eck: *const u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(eck, ECK_INDEX + PE_TYPE)
    }
}
#[inline]
fn table_ref_eq(a: TableRef, b: TableRef) -> bool {
    a.table == b.table && a.version == b.version
}
/// # Safety
///
/// `t` refers to a live table.
#[inline]
unsafe fn arrow(t: &TableRef) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        const_table_ref_arrow(core::ptr::from_ref(t).cast()).cast_mut()
    }
}

/// A local `Obj` (trivially destructible, 64 bytes).
#[repr(C, align(8))]
pub(crate) struct LocalObj(pub(crate) [u8; L::Obj_SIZE]);
impl LocalObj {
    /// `table->get_object(key)` = `m_clusters.get(key)`.
    ///
    /// # Safety
    ///
    /// `table` points to a live `Table` (a missing `key` throws `KeyNotFound`).
    pub(crate) unsafe fn get(table: *const u8, key: i64) -> LocalObj {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let mut o = LocalObj([0; L::Obj_SIZE]);
            o.0.as_mut_ptr().cast::<Obj>().write(Table::from_ptr(table).clusters.get(key));
            o
        }
    }
    #[inline]
    pub(crate) fn ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }
}

/// A `std::unique_ptr<LinkCollectionBase>` local.
struct LinkCollection(*mut u8);
impl LinkCollection {
    /// # Safety
    ///
    /// The collection is non-null.
    unsafe fn size(&self) -> usize {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let f: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vfn(self.0, 0x10));
            f(self.0)
        }
    }
    /// # Safety
    ///
    /// The collection is non-null and has more than `i` links.
    unsafe fn get_key(&self, i: usize) -> i64 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let f: unsafe extern "C-unwind" fn(*const u8, usize) -> i64 = core::mem::transmute(vfn(self.0, 0x20));
            f(self.0, i)
        }
    }
}
impl Drop for LinkCollection {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a non-null pointer is an owned collection; slot `VS_D0` is its deleting destructor.
            unsafe {
                let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(self.0, VS_D0));
                f(self.0)
            }
        }
    }
}
/// # Safety
///
/// `obj` points to a live `Obj` with the link collection column `col`.
unsafe fn linkcollection_ptr(obj: *const u8, col: i64) -> LinkCollection {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut p: *mut u8 = core::ptr::null_mut();
        obj_get_linkcollection_ptr(&mut p, obj.cast(), col);
        LinkCollection(p)
    }
}

/// A local `std::vector<ObjKey>` freed on scope exit.
pub(crate) struct KeyVec(pub(crate) CxxVec<8>);
impl Drop for KeyVec {
    fn drop(&mut self) {
        // SAFETY: the vector's buffer, if any, came from `operator new`.
        unsafe { self.0.free_storage() }
    }
}
/// # Safety
///
/// `v`'s buffer, if any, came from `operator new`.
#[inline]
unsafe fn push_key(v: &mut CxxVec<8>, k: i64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        v.push(&k.to_ne_bytes());
    }
}

// ---------------------------------------------------------------------------
// set_base_table / collect_dependencies / description
// ---------------------------------------------------------------------------

/// `void LinkMap::set_base_table(ConstTableRef table)`
///
/// # Safety
///
/// `lm` points to a live `LinkMap`; `table` refers to a live table.
#[export_name = "_ZN5realm7LinkMap14set_base_tableENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn link_map_set_base_table(lm: *mut u8, mut table: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if table_ref_eq(table, lm_base_table(lm)) {
            return;
        }
        let tables = lm_tables(lm);
        tables.end = tables.begin;
        push_table(tables, table);
        let types = lm_types(lm);
        types.end = types.begin;
        wr::<u8>(lm, LM_UNARY, 1);
        for i in 0..lm_nb_hops(lm) {
            let col = lm_col(lm, i);
            let ty = col_type(col);
            if ty == COL_TYPE_BACKLINK || (ty == COL_TYPE_LINK && col & ATTR_COLLECTION != 0) {
                wr::<u8>(lm, LM_UNARY, 0);
            }
            lm_types(lm).push(&(ty as i32).to_ne_bytes());
            table = table_get_opposite_table(Table::from_ptr(table.table), col);
            push_table(lm_tables(lm), table);
        }
    }
}
/// # Safety
///
/// `v`'s buffer, if any, came from `operator new`.
#[inline]
unsafe fn push_table(v: &mut CxxVec<16>, t: TableRef) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&(t.table as usize).to_ne_bytes());
        b[8..].copy_from_slice(&t.version.to_ne_bytes());
        v.push(&b);
    }
}

/// `void LinkMap::collect_dependencies(std::vector<TableKey>& tables) const`
///
/// # Safety
///
/// `lm` points to a live `LinkMap`; `tables` to a live
/// `std::vector<TableKey>`.
#[export_name = "_ZNK5realm7LinkMap20collect_dependenciesERSt6vectorINS_8TableKeyESaIS2_EE"]
pub unsafe extern "C-unwind" fn link_map_collect_dependencies(lm: *const u8, tables: *mut CxxVec<4>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = lm_tables(lm).len();
        for i in 0..n {
            let t = arrow(&*lm_table(lm, i));
            let k: u32 = crate::table::Table::from_ptr(t).key();
            let v = &mut *tables;
            let mut found = false;
            let mut p = v.begin;
            while p != v.end {
                if rd::<u32>(p, 0) == k {
                    found = true;
                    break;
                }
                p = p.add(4);
            }
            if !found {
                v.push(&k.to_ne_bytes());
            }
        }
    }
}

/// `std::string LinkMap::description(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::string`; `lm` points to a live `LinkMap`;
/// `state` to a live `SerialisationState`.
pub unsafe extern "C-unwind" fn link_map_description(ret: *mut u8, lm: *const u8, state: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_from_bytes(ret, b"");
        let g = StringGuard(ret);
        let n = lm_nb_hops(lm);
        for i in 0..n {
            if i < lm_tables(lm).len() && const_table_ref_bool(lm_table(lm, i).cast()) {
                let mut tmp = LocalString::new();
                { let t = *lm_table(lm, i); crate::sort_descriptor::eck_get_description_state(tmp.ptr(), lm_key(lm, i), t.table, t.version, state) };
                let tg = StringGuard(tmp.ptr());
                s_append(ret, s_bytes(tmp.ptr()));
                drop(tg);
                if i != n - 1 {
                    s_append(ret, VALUE_SEPARATOR);
                }
            }
        }
        core::mem::forget(g);
        ret
    }
}

// ---------------------------------------------------------------------------
// set_cluster
// ---------------------------------------------------------------------------

/// `void LinkMap::set_cluster(const Cluster*)` (inline, emitted out of line)
///
/// # Safety
///
/// `lm` points to a live `LinkMap` whose base table is set; `cluster`
/// points to a live `Cluster` of that table.
pub unsafe extern "C-unwind" fn link_map_set_cluster(lm: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let base = lm_base_table(lm);
        let alloc = arrow(&base); // Table::get_alloc() is the table itself
        let leaf = lm.add(LM_LEAF);
        let kind = match lm_type(lm, 0) as i64 {
            COL_TYPE_LINK => {
                let col = lm_col(lm, 0);
                if col & ATTR_LIST != 0 {
                    construct_at(leaf, Kind::Key, alloc);
                    wr::<u32>(lm, LM_LEAF_INDEX, LEAF_LIST);
                    Kind::Key
                } else if col & ATTR_DICTIONARY != 0 {
                    construct_at(leaf, Kind::Int, alloc);
                    wr::<u32>(lm, LM_LEAF_INDEX, LEAF_INT);
                    Kind::Int
                } else {
                    construct_at(leaf, Kind::Key, alloc);
                    wr::<u32>(lm, LM_LEAF_INDEX, LEAF_KEY);
                    Kind::Key
                }
            }
            COL_TYPE_BACKLINK => {
                construct_at(leaf, Kind::Backlink, alloc);
                wr::<u32>(lm, LM_LEAF_INDEX, LEAF_BACKLINK);
                Kind::Backlink
            }
            _ => {
                let mut list = [0usize; 2];
                util_terminate(c"Unreachable code".as_ptr().cast(), QUERY_EXPRESSION_HPP.as_ptr(), 0x63e, &mut list)
            }
        };
        crate::cluster::Cluster::from_ptr(cluster).init_leaf(lm_col(lm, 0), crate::cluster::leaf::Leaf::from_ptr(leaf, kind));
    }
}

#[inline]
fn leaf_array(lm: *const u8) -> ArrayPtr {
    ArrayPtr(lm.wrapping_add(LM_LEAF + PAYLOAD_ARRAY) as *mut u8)
}

// ---------------------------------------------------------------------------
// map_links
// ---------------------------------------------------------------------------

fn terminate_map_links() -> ! {
    let mut list = [0usize; 2];
    // SAFETY: the message and file name are NUL-terminated; `list` is an
    // empty argument list.
    unsafe {
        util_terminate(
            c"Invalid column type in LinkMap::map_links()".as_ptr().cast(),
            QUERY_EXPRESSION_CPP.as_ptr(),
            0x82,
            &mut list,
        )
    }
}

/// `bool LinkMap::map_links(size_t column, ObjKey key, LinkMapFunction) const`
///
/// # Safety
///
/// `lm` points to a live `LinkMap`, `column` is a hop index, `key` an
/// object of that hop's table, and `f` a valid callback.
pub unsafe extern "C-unwind" fn link_map_map_links_key(lm: *const u8, column: usize, key: i64, f: LinkFn) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        // !key || key.is_unresolved()
        if key < 0 {
            return true;
        }
        if column == lm_nb_hops(lm) {
            return (f.cb)(f.obj, key);
        }
        let ty = lm_type(lm, column) as i64;
        let col = lm_col(lm, column);
        let obj = LocalObj::get(arrow(&*lm_table(lm, column)), key);
        if col & ATTR_COLLECTION != 0 {
            let pe = lm_key(lm, column);
            match pe_type(pe) {
                PE_ALL => {
                    let coll = linkcollection_ptr(obj.ptr(), col);
                    let sz = coll.size();
                    for t in 0..sz {
                        if !link_map_map_links_key(lm, column + 1, coll.get_key(t), f) {
                            return false;
                        }
                    }
                }
                PE_KEY => {
                    // Mixed(StringData(key)): a std::string's data is never null.
                    let key = Mixed::from_text(s_bytes(pe.add(ECK_INDEX)));
                    return Dictionary::with_updated_owner(obj.ptr().cast(), col, |dict| {
                        dict.try_get(&key).is_none_or(|link| link_map_map_links_key(lm, column + 1, link.int_val(), f))
                    });
                }
                PE_NDX => {
                    let list = LnkLst::of(&*obj.ptr().cast::<Obj>(), col); // Throws
                    let sz = list.len();
                    if sz != 0 {
                        let mut ndx: usize = rd(pe, ECK_INDEX);
                        if ndx == NPOS {
                            ndx = sz - 1;
                        } else if ndx >= sz {
                            return true;
                        }
                        if !link_map_map_links_key(lm, column + 1, ObjListClass::key(&list, ndx), f) {
                            return false;
                        }
                    }
                }
                _ => {}
            }
            true
        } else if ty == COL_TYPE_LINK {
            link_map_map_links_key(lm, column + 1, obj_get_objkey(obj.ptr().cast(), col), f)
        } else if ty == COL_TYPE_BACKLINK {
            let keys = (*obj.ptr().cast::<Obj>()).all_backlinks(col);
            keys.iter().all(|key| link_map_map_links_key(lm, column + 1, *key, f))
        } else {
            terminate_map_links()
        }
    }
}

/// `void LinkMap::map_links(size_t column, size_t row, LinkMapFunction) const`
///
/// # Safety
///
/// `lm` points to a live `LinkMap` whose cluster is set, `row` is a row
/// of it, and `f` a valid callback.
#[export_name = "_ZNK5realm7LinkMap9map_linksEmmNS_4util11FunctionRefIFbNS_6ObjKeyEEEE"]
pub unsafe extern "C-unwind" fn link_map_map_links_row(lm: *const u8, column: usize, row: usize, f: LinkFn) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let ty = lm_type(lm, column) as i64;
        let col = lm_col(lm, column);
        if col & ATTR_COLLECTION != 0 {
            if col & ATTR_DICTIONARY != 0 {
                // mpark::get<ArrayInteger>(m_leaf)
                let leaf = ArrayPtr(lm.add(LM_LEAF) as *mut u8);
                if leaf.get(row) != 0 {
                    let pe = lm_key(lm, column);
                    let base = lm_base_table(lm);
                    let alloc = arrow(&base);
                    let mut top = crate::abi::array::stack_array(alloc);
                    let tp = top.ptr();
                    tp.set_parent(leaf.as_array_parent(), row);
                    tp.init_from_parent();
                    let attach = |tree: TreeRef<'_>, slot| {
                        tree.set_parent(tp.as_array_parent(), slot);
                        tree.init_from_parent();
                    };
                    with_tree(alloc, |values| attach(values, 1), |values: Tree<'_, MixE>| {
                        let range = if pe_type(pe) == PE_KEY {
                            let key = Mixed::from_text(s_bytes(pe.add(ECK_INDEX))).get_string();
                            let find = |keys: Tree<'_, StrE>| keys.find_first(key);
                            let Some(ndx) = with_tree(alloc, |keys| attach(keys, 0), find) else { return };
                            ndx..ndx + 1
                        } else {
                            0..values.len()
                        };
                        for ndx in range {
                            let m = values.get(ndx);
                            let is_link = m.m_type == MT_TYPED_LINK;
                            if is_link && !link_map_map_links_key(lm, column + 1, m.link().key, f) {
                                break;
                            }
                        }
                    });
                }
            } else {
                // ArrayList::get(row) or ArrayKey::get_as_ref(row): both read the Array.
                let r = leaf_array(lm).get_as_ref(row);
                if r != 0 {
                    let base = lm_base_table(lm);
                    let alloc = arrow(&base);
                    let attach = |tree: TreeRef<'_>| crate::bplustree::base_init_from_ref(tree, r);
                    with_tree(alloc, attach, |links: Tree<'_, KeyE>| {
                        let sz = links.len();
                        let mut start = 0usize;
                        let mut end = sz;
                        let pe = lm_key(lm, column);
                        if pe_type(pe) == PE_NDX {
                            start = rd(pe, ECK_INDEX);
                            if start == NPOS {
                                start = sz.wrapping_sub(1);
                            } else if start < sz {
                                end = start + 1;
                            }
                        }
                        let mut t = start;
                        while t < end {
                            if !link_map_map_links_key(lm, column + 1, links.get(t), f) {
                                break;
                            }
                            t += 1;
                        }
                    });
                }
            }
        } else if ty == COL_TYPE_LINK {
            // ArrayKey::get: stored value - 1.
            let k = leaf_array(lm).get(row).wrapping_sub(1);
            link_map_map_links_key(lm, column + 1, k, f);
        } else if ty == COL_TYPE_BACKLINK {
            let bl = lm.add(LM_LEAF);
            let sz = array_backlink_get_backlink_count(bl, row);
            for t in 0..sz {
                let k = array_backlink_get_backlink(bl, row, t);
                if !link_map_map_links_key(lm, column + 1, k, f) {
                    break;
                }
            }
        } else {
            terminate_map_links()
        }
    }
}

// ---------------------------------------------------------------------------
// get_links / count_links lambdas
// ---------------------------------------------------------------------------

/// The `[&](ObjKey key) { result.push_back(key); return true; }` trampoline.
///
/// # Safety
///
/// `obj` points to the caller's live `std::vector<ObjKey>`.
pub unsafe extern "C-unwind" fn get_links_fun(obj: *mut u8, key: i64) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v: *mut CxxVec<8> = rd(obj, 0);
        push_key(&mut *v, key);
        true
    }
}

/// The `[&](ObjKey) { ++count; return true; }` trampoline.
///
/// # Safety
///
/// `obj` points to the caller's live `usize` counter.
pub unsafe extern "C-unwind" fn count_links_fun(obj: *mut u8, _key: i64) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let c: *mut usize = rd(obj, 0);
        *c += 1;
        true
    }
}

/// `std::vector<ObjKey> LinkMap::get_links(size_t index) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::vector<ObjKey>`; `lm` points to
/// a live `LinkMap` whose cluster is set, and `index` is a row of it.
pub unsafe extern "C-unwind" fn link_map_get_links(ret: *mut CxxVec<8>, lm: *const u8, index: usize) -> *mut CxxVec<8> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ret.write(CxxVec::new());
        let g = KeyVecRef(ret);
        let mut cap: *mut CxxVec<8> = ret;
        link_map_map_links_row(lm, 0, index, LinkFn { obj: (&raw mut cap).cast(), cb: get_links_fun });
        core::mem::forget(g);
        ret
    }
}
struct KeyVecRef(*mut CxxVec<8>);
impl Drop for KeyVecRef {
    fn drop(&mut self) {
        // The caller's vector must not keep the freed buffer: clear it so
        // the caller's own cleanup cannot free it again.
        // SAFETY: a `KeyVecRef` is made only over the caller's live vector.
        unsafe {
            (*self.0).free_storage();
            *self.0 = CxxVec::new();
        }
    }
}

/// `size_t LinkMap::count_links(size_t row) const`
///
/// # Safety
///
/// `lm` points to a live `LinkMap` whose cluster is set, and `row` is a
/// row of it.
pub(crate) unsafe fn link_map_count_links(lm: *const u8, row: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut count = 0usize;
        let mut cap: *mut usize = &mut count;
        link_map_map_links_row(lm, 0, row, LinkFn { obj: (&raw mut cap).cast(), cb: count_links_fun });
        count
    }
}

// ---------------------------------------------------------------------------
// get_origin_objkeys
// ---------------------------------------------------------------------------

/// `std::vector<ObjKey> LinkMap::get_origin_objkeys(ObjKey key, size_t column) const`
///
/// # Safety
///
/// `ret` is uninitialized storage for a `std::vector<ObjKey>`; `lm` points to
/// a live `LinkMap`, and `column` is a hop index.
pub unsafe extern "C-unwind" fn link_map_get_origin_objkeys(
    ret: *mut CxxVec<8>,
    lm: *const u8,
    key: i64,
    column: usize,
) -> *mut CxxVec<8> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if column == lm_types(lm).len() {
            // return {key};
            let p = operator_new(8);
            wr::<i64>(p, 0, key);
            ret.write(CxxVec { begin: p, end: p.add(8), cap: p.add(8) });
            return ret;
        }
        let mut keys = KeyVec(CxxVec::new());
        link_map_get_origin_objkeys(&mut keys.0, lm, key, column + 1);
        ret.write(CxxVec::new());
        let g = KeyVecRef(ret);
        let r = &mut *ret;
        let origin_col = lm_col(lm, column);
        let origin = *lm_table(lm, column);
        let link_type = lm_type(lm, column) as i64;
        if link_type == COL_TYPE_BACKLINK {
            let link_table = table_get_opposite_table(Table::from_ptr(arrow(&origin)), origin_col);
            let link_col = table_get_opposite_column(Table::from_ptr(arrow(&origin)), origin_col);
            let mut p = keys.0.begin;
            while p != keys.0.end {
                let o = LocalObj::get(link_table.table, rd(p, 0));
                if link_col & ATTR_COLLECTION != 0 {
                    let coll = linkcollection_ptr(o.ptr(), link_col);
                    let sz = coll.size();
                    for i in 0..sz {
                        let x = coll.get_key(i);
                        if x != NULL_KEY {
                            push_key(r, x);
                        }
                    }
                } else if col_type(link_col) == COL_TYPE_LINK {
                    push_key(r, obj_get_objkey(o.ptr().cast(), link_col));
                }
                p = p.add(8);
            }
        } else {
            let target = *lm_table(lm, column + 1);
            let mut p = keys.0.begin;
            while p != keys.0.end {
                let o = LocalObj::get(arrow(&target), rd(p, 0));
                let o = &*o.ptr().cast::<Obj>();
                let origin = Table::from_ptr(const_table_ref_deref((&raw const origin).cast()));
                let cnt = o.backlink_count_from(origin, origin_col);
                for i in 0..cnt {
                    let k = o.backlink(o.backlink_column_of(origin, origin_col), i);
                    push_key(r, k);
                }
                p = p.add(8);
            }
        }
        core::mem::forget(g);
        ret
    }
}

// ---------------------------------------------------------------------------
// LinkMap(const LinkMap&)
// ---------------------------------------------------------------------------

/// `LinkMap::LinkMap(const LinkMap&)`
///
/// # Safety
///
/// `this` is uninitialized storage for a `LinkMap`; `other` points to a live
/// one.
pub unsafe extern "C-unwind" fn link_map_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_copy(this, other);
    }
}

// ---------------------------------------------------------------------------
// BPlusTree<Mixed|StringData>(Allocator&)
// ---------------------------------------------------------------------------

/// `BPlusTree<Mixed>::BPlusTree(Allocator&)`
///
/// # Safety
///
/// `p` is uninitialized storage for a `BPlusTree<Mixed>`; `alloc` points to
/// a live `Allocator`.
pub unsafe extern "C-unwind" fn bptree_mixed_c1(p: *mut u8, alloc: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe { crate::bpt::construct_tree::<MixE>(p, alloc) }
}
