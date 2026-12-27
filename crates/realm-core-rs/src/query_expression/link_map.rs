//! `LinkMap` (query_expression.cpp and the members query_expression.o
//! emitted out of line), `LnkLst(const Obj&, ColKey)` / `LnkLst::get` and
//! the two `BPlusTree<T>(Allocator&)` constructors.
//!
//! The default/copy construction and destruction helpers live in
//! query_engine/strings.rs (StringNodeFulltext owns a LinkMap too).

use crate::bplustree::TreeRef;
use crate::table::Table;
use super::*;
use crate::abi::array::ArrayPtr;
use crate::cluster::leaf::{construct_at, Kind};
use crate::dictionary::tree;
use crate::query_engine::strings::{
    link_map_copy, link_map_target_table, ECK_INDEX, ECK_SIZE, LM_KEYS, LM_LEAF, LM_LEAF_INDEX, LM_TABLES, LM_TYPES,
    LM_UNARY, PE_TYPE,
};
use crate::array_backlink::{
    get_backlink as array_backlink_get_backlink,
    get_backlink_count as array_backlink_get_backlink_count,
};
use crate::cluster::{cluster_init_leaf, cluster_tree_get};
use crate::collection::{update_unresolved, virtual2real_vec as virtual2real};
use crate::dictionary::d1 as dictionary_d1;
use crate::exceptions::invalid_argument_c1;
use crate::bpt::Tree;
use crate::lst::key::KeyE;
use crate::obj::{
    build_index as obj_build_index, get_alloc as obj_get_alloc, get_t_key as obj_get_objkey,
};
use crate::obj::backlinks::{
    get_backlink_count_origin as obj_get_backlink_count, get_backlink_origin as obj_get_backlink,
};
use crate::obj::collections::{
    get_dictionary as obj_get_dictionary, get_linkcollection_ptr as obj_get_linkcollection_ptr,
};
use crate::table::columns::get_opposite_column as table_get_opposite_column;
use crate::table_ref::{const_table_ref_bool, const_table_ref_deref};
use crate::terminate::terminate as util_terminate;
use crate::collection::out_of_bounds as collection_out_of_bounds;
use crate::dictionary::try_get as dictionary_try_get;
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
const LEAF_VALUELESS: u32 = u32::MAX;
/// `ArrayKey`, `ArrayList`, `ArrayBacklink`: the `Array` after the payload vptr.
const PAYLOAD_ARRAY: usize = 8;

const _: () = assert!(L::Table_m_clusters == 0x360 && L::Table_m_key == 0x398 && L::Obj_SIZE == 64);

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
    #[link_name = "_ZTVN5realm9ArrayListE"]
    static ARRAY_LIST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm6LnkLstE"]
    static LNKLST_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3LstINS_6ObjKeyEEE"]
    static LST_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm19ObjCollectionParentE"]
    static OCP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TI_INVALID_ARGUMENT: u8;
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEEE"]
    static BPT_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeE"]
    static BPT_OBJKEY_LEAF_VTABLE: [*const u8; 0];
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm6LnkLst4sizeEv"]
    fn lnklst_size(this: *const u8) -> usize;
    #[link_name = "_ZN5realm9BPlusTreeINS_6ObjKeyEED1Ev"]
    fn bptree_objkey_d1(this: *mut u8);
    #[link_name = "_ZN5realm9BPlusTreeINS_10StringDataEED1Ev"]
    fn bptree_string_d1(this: *mut u8);
    #[link_name = "_ZN5realm9BPlusTreeINS_5MixedEED1Ev"]
    fn bptree_mixed_d1(this: *mut u8);
    #[link_name = "_ZNK5realm9BPlusTreeINS_5MixedEE3getEm"]
    fn bptree_mixed_get(ret: *mut Mixed, this: *const u8, n: usize) -> *mut Mixed;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_d1(this: *mut u8);
    #[link_name = "_ZNK5realm3LstINS_6ObjKeyEE4sizeEv"]
    fn lst_objkey_size(this: *const u8) -> usize;
    #[link_name = "_ZNK5realm3LstINS_6ObjKeyEE16init_from_parentEb"]
    fn lst_objkey_init_from_parent(this: *const u8, allow_create: bool) -> u32;
    #[link_name = "_ZN5realm9Allocator19get_content_versionEv"]
    fn allocator_get_content_version(alloc: *mut u8) -> u64;
    // link_translator.rs weak thunks (copy_replication.o first-defines these).
    fn realm_rs_lt_lst_objkey_d1(this: *mut u8);
    fn realm_rs_lt_ocb_lst_d2(this: *mut u8);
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
            cluster_tree_get(o.0.as_mut_ptr(), table.add(L::Table_m_clusters), key);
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
            let k: u32 = rd(t, L::Table_m_key);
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
#[export_name = "_ZNK5realm7LinkMap11descriptionB5cxx11ERNS_4util10serializer18SerialisationStateE"]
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

/// Destroys the engaged `m_leaf` alternative (`mpark::variant` reset).
///
/// # Safety
///
/// `lm` points to a live `LinkMap`.
unsafe fn leaf_reset(lm: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<u32>(lm, LM_LEAF_INDEX) != LEAF_VALUELESS {
            crate::query_engine::strings::link_map_leaf_destroy(lm);
        }
    }
}

/// `void LinkMap::set_cluster(const Cluster*)` (inline, emitted out of line)
///
/// # Safety
///
/// `lm` points to a live `LinkMap` whose base table is set; `cluster`
/// points to a live `Cluster` of that table.
#[export_name = "_ZN5realm7LinkMap11set_clusterEPKNS_7ClusterE"]
pub unsafe extern "C-unwind" fn link_map_set_cluster(lm: *mut u8, cluster: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let base = lm_base_table(lm);
        let alloc = arrow(&base); // Table::get_alloc() is the table itself
        let leaf = lm.add(LM_LEAF);
        let payload = match lm_type(lm, 0) as i64 {
            COL_TYPE_LINK => {
                let col = lm_col(lm, 0);
                if col & ATTR_LIST != 0 {
                    leaf_reset(lm);
                    construct_at(leaf, Kind::Key, alloc);
                    let vt = (&raw const ARRAY_LIST_VTABLE).cast::<u8>();
                    wr::<*const u8>(leaf, 0, vt.add(0x10));
                    wr::<*const u8>(leaf, PAYLOAD_ARRAY, vt.add(0x58));
                    wr::<*const u8>(leaf, PAYLOAD_ARRAY + L::Array_ARRAYPARENT_BASE, vt.add(0x98));
                    wr::<u32>(lm, LM_LEAF_INDEX, LEAF_LIST);
                    leaf
                } else if col & ATTR_DICTIONARY != 0 {
                    leaf_reset(lm);
                    construct_at(leaf, Kind::Int, alloc);
                    wr::<u32>(lm, LM_LEAF_INDEX, LEAF_INT);
                    leaf.add(L::Array_SIZE)
                } else {
                    leaf_reset(lm);
                    construct_at(leaf, Kind::Key, alloc);
                    wr::<u32>(lm, LM_LEAF_INDEX, LEAF_KEY);
                    leaf
                }
            }
            COL_TYPE_BACKLINK => {
                leaf_reset(lm);
                construct_at(leaf, Kind::Backlink, alloc);
                wr::<u32>(lm, LM_LEAF_INDEX, LEAF_BACKLINK);
                leaf
            }
            _ => {
                let mut list = [0usize; 2];
                util_terminate(c"Unreachable code".as_ptr().cast(), QUERY_EXPRESSION_HPP.as_ptr(), 0x63e, &mut list)
            }
        };
        cluster_init_leaf(cluster, lm_col(lm, 0), payload);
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

/// A `Dictionary` local destroyed on scope exit.
struct LocalDict([u64; L::Dictionary_SIZE / 8]);
struct DictGuard(*mut u8);
impl Drop for DictGuard {
    fn drop(&mut self) {
        // SAFETY: a `DictGuard` is made only over a built `Dictionary`.
        unsafe { dictionary_d1(self.0) }
    }
}

/// A `LnkLst` local destroyed on scope exit (`~LnkLst()`: own vptrs, then
/// `~Lst<ObjKey>` and `~ObjCollectionBase<LstBase>`).
#[repr(C, align(16))]
struct LocalLnkLst([u8; L::LnkLst_SIZE]);
struct LnkLstGuard(*mut u8);
impl Drop for LnkLstGuard {
    fn drop(&mut self) {
        // SAFETY: an `LnkLstGuard` is made only over a built `LnkLst`.
        unsafe {
            let vt = (&raw const LNKLST_VTABLE).cast::<u8>();
            wr::<*const u8>(self.0, 0, vt.add(0x10));
            wr::<*const u8>(self.0, 8, vt.add(0x1d8));
            realm_rs_lt_lst_objkey_d1(self.0.add(0x28));
            realm_rs_lt_ocb_lst_d2(self.0);
        }
    }
}

/// `bool LinkMap::map_links(size_t column, ObjKey key, LinkMapFunction) const`
///
/// # Safety
///
/// `lm` points to a live `LinkMap`, `column` is a hop index, `key` an
/// object of that hop's table, and `f` a valid callback.
#[export_name = "_ZNK5realm7LinkMap9map_linksEmNS_6ObjKeyENS_4util11FunctionRefIFbS1_EEE"]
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
                    let mut d = LocalDict([0; L::Dictionary_SIZE / 8]);
                    let dp = d.0.as_mut_ptr().cast::<u8>();
                    obj_get_dictionary(dp, obj.ptr().cast(), col);
                    let _g = DictGuard(dp);
                    let s = s_bytes(pe.add(ECK_INDEX));
                    // Mixed(StringData(key)): a std::string's data is never null.
                    let k = Mixed { m_type: MT_STRING, _pad: 0, w: [s.as_ptr() as u64, s.len() as u64] };
                    let mut opt = [0u64; 4];
                    dictionary_try_get(opt.as_mut_ptr().cast(), dp, k);
                    if opt[3] as u8 != 0 && !link_map_map_links_key(lm, column + 1, opt[1] as i64, f) {
                        return false;
                    }
                }
                PE_NDX => {
                    let mut l = LocalLnkLst([0; L::LnkLst_SIZE]);
                    let lp = l.0.as_mut_ptr();
                    lnklst_c1(lp, obj.ptr(), col);
                    let _g = LnkLstGuard(lp);
                    let sz = lnklst_size(lp);
                    if sz != 0 {
                        let mut ndx: usize = rd(pe, ECK_INDEX);
                        if ndx == NPOS {
                            ndx = sz - 1;
                        } else if ndx >= sz {
                            return true;
                        }
                        if !link_map_map_links_key(lm, column + 1, lnklst_get(lp, ndx), f) {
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
            let mut v = KeyVec(CxxVec::new());
            crate::obj::backlinks::get_all_backlinks((&raw mut v.0).cast(), obj.ptr().cast(), col);
            let mut p = v.0.begin;
            while p != v.0.end {
                if !link_map_map_links_key(lm, column + 1, rd(p, 0), f) {
                    return false;
                }
                p = p.add(8);
            }
            true
        } else {
            terminate_map_links()
        }
    }
}

/// `BPlusTree<ObjKey> links(alloc)` on the stack.
struct KeyTree([u64; crate::cluster_tree::links::BPT_SIZE / 8]);
struct KeyTreeGuard(*mut u8);
impl Drop for KeyTreeGuard {
    fn drop(&mut self) {
        // SAFETY: a `KeyTreeGuard` is made only over a built `BPlusTree<ObjKey>`.
        unsafe { bptree_objkey_d1(self.0) }
    }
}
/// A `BPlusTree<Mixed>` / `BPlusTree<StringData>` local destroyed on exit.
#[repr(C, align(16))]
struct LocalTree([u8; TREE_BYTES]);
const TREE_BYTES: usize = if L::BPlusTreeString_SIZE > L::BPlusTreeMixed_SIZE { L::BPlusTreeString_SIZE } else { L::BPlusTreeMixed_SIZE };
struct TreeGuard(*mut u8, unsafe extern "C-unwind" fn(*mut u8));
impl Drop for TreeGuard {
    fn drop(&mut self) {
        // SAFETY: a `TreeGuard` is made only over a built tree, with that tree's destructor.
        unsafe { (self.1)(self.0) }
    }
}

/// `BPlusTree<StringData>::find_first(value)`: the C++ lambda, traversed by
/// its out-of-line `FunctionRef` trampoline.
///
/// # Safety
///
/// `t` points to a live `BPlusTree<StringData>`.
unsafe fn string_tree_find_first(t: *const u8, s: &[u8]) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        #[repr(C)]
        struct Cap {
            result: *mut usize,
            data: *const u8,
            size: usize,
        }
        let mut result = NPOS;
        let mut c = Cap { result: &mut result, data: s.as_ptr(), size: s.len() };
        // The lambda's body (its `_FUN` comdat is first defined by
        // collection.cpp.o, so it is mirrored here rather than called).
        /// # Safety
        ///
        /// `obj` points to the traversal's `Cap` and `node` to a live leaf of the tree.
        unsafe extern "C-unwind" fn cb(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
            // SAFETY: the caller's contract (see `# Safety`).
            unsafe {
                let c = &*(obj as *const Cap);
                let leaf = node.add(L::BPlusTreeString_LeafNode_ARRAY_BASE);
                let sz = crate::array_string::size(leaf);
                let value = crate::array_string_short::StringData { data: c.data, size: c.size };
                let i = crate::array_string::find_first(leaf, value, 0, sz);
                if i < sz {
                    *c.result = i + offset;
                    return tree::STOP;
                }
                tree::ADVANCE
            }
        }
        tree::traverse(t, (&raw mut c).cast(), cb as *const u8);
        result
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
                    let mut vb = LocalTree([0; TREE_BYTES]);
                    let values = vb.0.as_mut_ptr();
                    bptree_mixed_c1(values, alloc);
                    let _vg = TreeGuard(values, bptree_mixed_d1);
                    tree::set_parent(values, tp.as_array_parent(), 1);
                    tree::init_from_parent(values);
                    let mut start = 0usize;
                    let mut end = tree::size(values);
                    if pe_type(pe) == PE_KEY {
                        let mut kb = LocalTree([0; TREE_BYTES]);
                        let keys = kb.0.as_mut_ptr();
                        bptree_string_c1(keys, alloc);
                        let _kg = TreeGuard(keys, bptree_string_d1);
                        tree::set_parent(keys, tp.as_array_parent(), 0);
                        tree::init_from_parent(keys);
                        start = string_tree_find_first(keys, s_bytes(pe.add(ECK_INDEX)));
                        if start == NPOS {
                            return;
                        }
                        end = start + 1;
                    }
                    while start < end {
                        let mut m = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
                        bptree_mixed_get(&mut m, values, start);
                        if m.m_type == MT_TYPED_LINK && !link_map_map_links_key(lm, column + 1, m.w[0] as i64, f) {
                            break;
                        }
                        start += 1;
                    }
                }
            } else {
                // ArrayList::get(row) or ArrayKey::get_as_ref(row): both read the Array.
                let r = leaf_array(lm).get_as_ref(row);
                if r != 0 {
                    let base = lm_base_table(lm);
                    let alloc = arrow(&base);
                    let mut kt = KeyTree([0; crate::cluster_tree::links::BPT_SIZE / 8]);
                    let links = kt.0.as_mut_ptr().cast::<u8>();
                    crate::cluster_tree::links::construct_bptree(
                        links,
                        (&raw const BPT_OBJKEY_VTABLE).cast(),
                        (&raw const BPT_OBJKEY_LEAF_VTABLE).cast(),
                        alloc,
                    );
                    let _g = KeyTreeGuard(links);
                    crate::query_engine::bptree_init_from_ref(TreeRef::from_ptr(links), r);
                    let sz: usize = rd(links, L::BPlusTreeBase_m_size);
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
                        if !link_map_map_links_key(lm, column + 1, Tree::<KeyE>::from_ptr(links).get(t), f) {
                            break;
                        }
                        t += 1;
                    }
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
#[export_name = "_ZZN5realm4util11FunctionRefIFbNS_6ObjKeyEEEC4IZNKS_7LinkMap9get_linksEmRSt6vectorIS2_SaIS2_EEEUlS2_E_EEOT_ENUlPvS2_E_4_FUNESE_S2_"]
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
#[export_name = "_ZZN5realm4util11FunctionRefIFbNS_6ObjKeyEEEC4IZNKS_7LinkMap11count_linksEmEUlS2_E_EEOT_ENUlPvS2_E_4_FUNESA_S2_"]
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
#[export_name = "_ZNK5realm7LinkMap9get_linksEm"]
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
#[export_name = "_ZNK5realm7LinkMap18get_origin_objkeysENS_6ObjKeyEm"]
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
                let cnt = obj_get_backlink_count(o.ptr().cast(), const_table_ref_deref((&raw const origin).cast()), origin_col);
                for i in 0..cnt {
                    let k = obj_get_backlink(o.ptr().cast(), const_table_ref_deref((&raw const origin).cast()), origin_col, i);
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
#[export_name = "_ZN5realm7LinkMapC1ERKS0_"]
pub unsafe extern "C-unwind" fn link_map_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        link_map_copy(this, other);
    }
}

// ---------------------------------------------------------------------------
// LnkLst
// ---------------------------------------------------------------------------

fn throw_invalid_argument(msg: &[u8]) -> ! {
    let pe = crate::cxx::PendingException::new(L::InvalidArgument_SIZE);
    // SAFETY: the pending exception has room for an `InvalidArgument`, built
    // from `msg`'s bytes; it is thrown with that type's typeinfo and destructor.
    unsafe {
        invalid_argument_c1(pe.ptr(), 0xbb9, msg.len(), msg.as_ptr());
        pe.throw(&raw const TI_INVALID_ARGUMENT, invalid_argument_d1_c)
    }
}
/// # Safety
///
/// `p` points to a live `InvalidArgument`, which is dead afterwards.
unsafe extern "C" fn invalid_argument_d1_c(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        invalid_argument_d1(p)
    }
}

/// `LnkLst::LnkLst(const Obj& owner, ColKey col_key)` (with `Lst<ObjKey>`'s
/// constructor and `set_owner` inlined): every member as the oracle's stores
/// leave it.
///
/// # Safety
///
/// `this` is uninitialized storage for a `LnkLst`; `owner` points to a live
/// `Obj` with the list column `col`.
#[export_name = "_ZN5realm6LnkLstC1ERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn lnklst_c1(this: *mut u8, owner: *const u8, col: i64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let vt = (&raw const LNKLST_VTABLE).cast::<u8>();
        wr::<*const u8>(this, 0, vt.add(0x10));
        wr::<*const u8>(this, 8, vt.add(0x1d8));
        core::ptr::write_bytes(this.add(0x10), 0, 0x18);
        core::ptr::write_bytes(this.add(0x40), 0, 0x10);
        wr::<u8>(this, 0x50, 0);
        core::ptr::write_bytes(this.add(0x58), 0, 0x10);
        wr::<i64>(this, 0x68, -1);
        wr::<u64>(this, 0x70, 0);
        core::ptr::write_bytes(this.add(0x78), 0, 0x10);
        wr::<i64>(this, 0x88, -1);
        wr::<u32>(this, 0x90, 0);
        wr::<u8>(this, 0x94, 0);
        core::ptr::write_bytes(this.add(0x98), 0, 0x10);
        wr::<u64>(this, 0xa8, 0);
        wr::<i64>(this, 0xb0, col);
        core::ptr::write_bytes(this.add(0xb8), 0, 0x10);
        wr::<u32>(this, 0xc8, 0);
        wr::<u8>(this, 0xcc, ((col >> 26) & 1) as u8);
        core::ptr::write_bytes(this.add(0xd0), 0, 0x18);
        wr::<*const u8>(this, 0x38, (&raw const OCP_VTABLE).cast::<u8>().add(0x10));
        let lvt = (&raw const LST_OBJKEY_VTABLE).cast::<u8>();
        wr::<*const u8>(this, 0x28, lvt.add(0x10));
        wr::<*const u8>(this, 0x30, lvt.add(0x190));
        // check_column_type<ObjKey>(col_key)
        let ty = col_type(col);
        if col & ATTR_LIST == 0 {
            if ty != 6 {
                unwind_lnklst(this, || throw_invalid_argument(b"Property not a list"));
            }
            if col != i64::MAX {
                unwind_lnklst(this, || throw_invalid_argument(b"Property not a list or set"));
            }
        } else if col != i64::MAX && ty != COL_TYPE_LINK {
            unwind_lnklst(this, || throw_invalid_argument(b"Property not a list or set"));
        }
        // set_owner(owner, col_key)
        let g = LnkLstGuard(this);
        wr::<*mut u8>(this, 0xd0, this.add(0x38));
        core::ptr::copy_nonoverlapping(owner, this.add(0x58), 0x3d);
        let idx = obj_build_index(owner.cast(), col);
        wr::<u64>(this, 0xa8, idx);
        if rd::<u64>(owner, 0) != 0 || rd::<u64>(owner, 8) != 0 {
            wr::<*mut u8>(this, 0xd8, obj_get_alloc(owner.cast()));
        }
        core::mem::forget(g);
    }
}
/// Runs `f` (which throws) with the partly built `LnkLst` destroyed on unwind.
///
/// # Safety
///
/// `this` points to a partly built `LnkLst` whose bases are built.
unsafe fn unwind_lnklst(this: *mut u8, f: impl FnOnce()) {
    struct G(*mut u8);
    impl Drop for G {
        fn drop(&mut self) {
            // SAFETY: `G` is made only over a `LnkLst` whose list and
            // `ObjCollectionBase` parts are built (the caller's contract).
            unsafe {
                realm_rs_lt_lst_objkey_d1(self.0.add(0x28));
                realm_rs_lt_ocb_lst_d2(self.0);
            }
        }
    }
    let g = G(this);
    f();
    core::mem::forget(g);
}

/// `ObjKey LnkLst::get(size_t ndx) const` (inline, emitted out of line):
/// `ObjCollectionBase::update_if_needed()`, the bounds check against
/// `size()`, then `m_tree->get(virtual2real(ndx))`.
///
/// # Safety
///
/// `this` points to a live `LnkLst` (an index past the end throws).
#[export_name = "_ZNK5realm6LnkLst3getEm"]
pub unsafe extern "C-unwind" fn lnklst_get(this: *mut u8, ndx: usize) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        const UNRESOLVED: usize = 0x10;
        const LIST: usize = 0x28;
        const CONTENT_VERSION: usize = 0xb8;
        const STORAGE_VERSION: usize = 0xc8;
        const PARENT: usize = 0xd0;
        const ALLOC: usize = 0xd8;
        const TREE: usize = 0xe0;
        let list = this.add(LIST);
        let unres = this.add(UNRESOLVED) as *mut CxxVec<8>;
        let parent: *mut u8 = rd(this, PARENT);
        // UpdateStatus: Detached 0, Updated 1, NoChange 2
        let mut detached = parent.is_null();
        if !detached {
            let f: unsafe extern "C-unwind" fn(*mut u8) -> u32 = core::mem::transmute(vfn(parent, 0x50));
            let st = f(parent);
            if st == 0 {
                detached = true;
            } else {
                let cv = allocator_get_content_version(rd(this, ALLOC));
                let g: unsafe extern "C-unwind" fn(*mut u8) -> u32 = core::mem::transmute(vfn(parent, 0x78));
                let sv = g(parent);
                let mut reinit = true;
                if cv == rd::<u64>(this, CONTENT_VERSION) && sv == rd::<u32>(this, STORAGE_VERSION) {
                    if st == 2 {
                        let t: *mut u8 = rd(this, TREE);
                        reinit = t.is_null() || rd::<usize>(t, 8) == 0;
                    } else if st != 1 {
                        std::process::abort();
                    }
                } else {
                    wr::<u64>(this, CONTENT_VERSION, cv);
                    wr::<u32>(this, STORAGE_VERSION, sv);
                }
                if reinit {
                    match lst_objkey_init_from_parent(list, false) {
                        0 => detached = true,
                        1 => update_unresolved(unres.cast(), rd(this, TREE)),
                        _ => {}
                    }
                }
            }
        }
        if detached {
            let t: *mut u8 = rd(this, TREE);
            wr::<*mut u8>(this, TREE, core::ptr::null_mut());
            if !t.is_null() {
                let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(t, VS_D0));
                f(t);
            }
            (*unres).end = (*unres).begin;
        }
        let cur = lst_objkey_size(list) - (*unres).len();
        if ndx >= cur {
            collection_out_of_bounds(this, c"get()".as_ptr().cast(), ndx, cur);
        }
        let tree_p: *mut u8 = rd(this, TREE);
        Tree::<KeyE>::from_ptr(tree_p).get(virtual2real(unres.cast(), ndx))
    }
}

// ---------------------------------------------------------------------------
// BPlusTree<Mixed|StringData>(Allocator&)
// ---------------------------------------------------------------------------

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVN5realm9BPlusTreeINS_5MixedEEE"]
    static BPT_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_5MixedEE8LeafNodeE"]
    static BPT_MIXED_LEAF_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_10StringDataEEE"]
    static BPT_STRING_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_10StringDataEE8LeafNodeE"]
    static BPT_STRING_LEAF_VTABLE: [*const u8; 0];
}

/// `BPlusTreeBase(alloc)` + `BPlusTreeLeaf(this)`.
///
/// # Safety
///
/// `p` is uninitialized storage for the tree, `tree_vt` is its vtable and
/// `alloc` points to a live `Allocator`.
unsafe fn tree_base_init(p: *mut u8, tree_vt: *const u8, alloc: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        crate::bplustree::construct_tree_base(p, tree_vt.add(0x10), alloc);
    }
}

/// `BPlusTree<Mixed>::BPlusTree(Allocator&)`
///
/// # Safety
///
/// `p` is uninitialized storage for a `BPlusTree<Mixed>`; `alloc` points to
/// a live `Allocator`.
#[export_name = "_ZN5realm9BPlusTreeINS_5MixedEEC1ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn bptree_mixed_c1(p: *mut u8, alloc: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        tree_base_init(p, (&raw const BPT_MIXED_VTABLE).cast(), alloc);
        crate::array_mixed::ctor_complete(p.add(tree::LEAF + tree::LEAF_ARRAY), alloc);
        let lv = (&raw const BPT_MIXED_LEAF_VTABLE).cast::<u8>();
        wr::<*const u8>(p, tree::LEAF, lv.add(0x10));
        wr::<*const u8>(p, tree::LEAF + tree::LEAF_ARRAY, lv.add(0xa0));
        wr::<*const u8>(p, tree::LEAF + tree::LEAF_ARRAY + L::ArrayMixed_ARRAY_BASE, lv.add(0xe8));
        wr::<*const u8>(p, tree::LEAF + tree::LEAF_ARRAY + L::ArrayMixed_ARRAY_BASE + L::Array_ARRAYPARENT_BASE, lv.add(0x128));
    }
}

/// `BPlusTree<StringData>::BPlusTree(Allocator&)`
///
/// # Safety
///
/// `p` is uninitialized storage for a `BPlusTree<StringData>`; `alloc` points
/// to a live `Allocator`.
#[export_name = "_ZN5realm9BPlusTreeINS_10StringDataEEC1ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn bptree_string_c1(p: *mut u8, alloc: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        tree_base_init(p, (&raw const BPT_STRING_VTABLE).cast(), alloc);
        crate::array_string::ctor_c1(p.add(tree::LEAF + tree::LEAF_ARRAY), alloc);
        let lv = (&raw const BPT_STRING_LEAF_VTABLE).cast::<u8>();
        wr::<*const u8>(p, tree::LEAF, lv.add(0x10));
        wr::<*const u8>(p, tree::LEAF + tree::LEAF_ARRAY, lv.add(0xa0));
    }
}
