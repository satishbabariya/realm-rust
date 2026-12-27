//! `ClusterTree::remove_all_links(CascadeState&)`: for every cluster and every
//! column of the owning table, remove the backlinks that this table's outgoing
//! links created (and nullify incoming forward links through backlink
//! columns), then let the table delete the objects that lost their last strong
//! link.
//!
//! The C++ builds its leaf accessors (`ArrayInteger`, `ArrayKey`,
//! `ArrayTypedLink`, `ArrayMixed`, `ArrayBacklink`, `BPlusTree<ObjKey/ObjLink/
//! Mixed>`) on the stack and collects link values into `std::vector`s; the
//! vectors' heap blocks are mirrored exactly (`reserve(size)` for `get_all`,
//! `{x}` for one element, doubling growth for `push_back`).

use crate::bplustree::TreeRef;
use crate::table::Table;
use super::*;
use crate::abi::array::stack_array;

const COL_TYPE_MIXED: u64 = 6;
const COL_TYPE_LINK: u64 = 12;
const COL_TYPE_BACKLINK: u64 = 14;
const COL_TYPE_TYPEDLINK: u64 = 16;
const ATTR_COLLECTION: i64 = 0x3800_0000;
const ATTR_LIST_OR_SET: i64 = 0x2800_0000;
const ATTR_DICTIONARY: i64 = 0x1000_0000;
const MIXED_TYPE_TYPEDLINK: u32 = L::Mixed_TYPE_TYPEDLINK;
const TABLE_KEY_NULL: u32 = 0x7fff_ffff;

/// A `std::vector<T>` of trivially copyable `T` (`ES` bytes), owned by Rust.
#[repr(C)]
pub(crate) struct CxxVec<const ES: usize> {
    begin: *mut u8,
    end: *mut u8,
    cap: *mut u8,
}
impl<const ES: usize> CxxVec<ES> {
    fn new() -> Self {
        CxxVec { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut() }
    }
    fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / ES
    }
    /// `reserve(n)` on an empty vector.
    unsafe fn reserve_empty(&mut self, n: usize) {
        if n > (isize::MAX as usize) / ES {
            throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        if n == 0 {
            return;
        }
        let p = operator_new(n * ES);
        self.begin = p;
        self.end = p;
        self.cap = p.add(n * ES);
    }
    /// `push_back(v)`: libstdc++ `_M_realloc_insert` doubles (minimum 1).
    unsafe fn push(&mut self, v: &[u8; ES]) {
        if self.end == self.cap {
            let size = self.len();
            let max = (isize::MAX as usize) / ES;
            let mut len = size + core::cmp::max(size, 1);
            if len < size || len > max {
                len = max;
            }
            let new_start = operator_new(len * ES);
            core::ptr::copy_nonoverlapping(v.as_ptr(), new_start.add(size * ES), ES);
            if size != 0 {
                core::ptr::copy_nonoverlapping(self.begin, new_start, size * ES);
            }
            if !self.begin.is_null() {
                operator_delete(self.begin, self.cap as usize - self.begin as usize);
            }
            self.begin = new_start;
            self.end = new_start.add((size + 1) * ES);
            self.cap = new_start.add(len * ES);
        } else {
            core::ptr::copy_nonoverlapping(v.as_ptr(), self.end, ES);
            self.end = self.end.add(ES);
        }
    }
    /// `std::vector<T>{v}`
    unsafe fn one(v: &[u8; ES]) -> Self {
        let p = operator_new(ES);
        core::ptr::copy_nonoverlapping(v.as_ptr(), p, ES);
        CxxVec { begin: p, end: p.add(ES), cap: p.add(ES) }
    }
    pub(crate) fn ptr(&self) -> *const u8 {
        (self as *const Self).cast()
    }
}
impl<const ES: usize> Drop for CxxVec<ES> {
    fn drop(&mut self) {
        if !self.begin.is_null() {
            unsafe { operator_delete(self.begin, self.cap as usize - self.begin as usize) }
        }
    }
}

#[inline]
fn objkey_bytes(k: i64) -> [u8; 8] {
    k.to_ne_bytes()
}
#[inline]
fn objlink_bytes(key: i64, table_key: u32) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&key.to_ne_bytes());
    b[8..12].copy_from_slice(&table_key.to_ne_bytes());
    b
}
/// `ObjLink` held by a `Mixed` of type TypedLink (`link_val` at +8).
#[inline]
unsafe fn mixed_link_bytes(m: &Mixed) -> [u8; 16] {
    let p = (m as *const Mixed).cast::<u8>().add(8);
    let mut b = [0u8; 16];
    core::ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 16);
    b
}
#[inline]
unsafe fn mixed_is_typed_link(m: &Mixed) -> bool {
    *(m as *const Mixed).cast::<u32>() == MIXED_TYPE_TYPEDLINK
}

/// Placement-construct an `ArrayPayload`-first leaf array (`ArrayKey`,
/// `ArrayTypedLink`, `ArrayBacklink`): ArrayPayload vptr at 0, the private
/// `Array` base at +8. `vt` is the class's address points base (`_ZTV` + 16 is
/// the payload vptr, +0x58 the Array vptr, +0x98 the ArrayParent vptr).
unsafe fn construct_payload_first(p: *mut u8, vt: *const u8, payload_vp: usize, alloc: *const u8) {
    core::ptr::write_bytes(p, 0, 8 + L::Array_SIZE);
    *fld::<*const u8>(p, 0) = vt.add(payload_vp);
    *fld::<*const u8>(p, 8) = vt.add(payload_vp + 0x48);
    *fld::<*const u8>(p, 8 + PARENT_BASE) = vt.add(payload_vp + 0x88);
    *fld::<*const u8>(p, 8 + L::Array_m_alloc) = alloc;
}

/// Placement-construct `BPlusTree<ObjKey>` / `BPlusTree<ObjLink>` (inline
/// constructor): BPlusTreeBase fields, then the leaf cache `LeafNode(this)`.
pub(crate) unsafe fn construct_bptree(p: *mut u8, tree_vt: *const u8, leaf_vt: *const u8, alloc: *const u8) {
    core::ptr::write_bytes(p, 0, BPT_SIZE);
    *fld::<*const u8>(p, 0) = tree_vt.add(0x10);
    *fld::<*const u8>(p, L::BPlusTreeBase_m_alloc) = alloc;
    *fld::<usize>(p, L::BPlusTreeBase_m_cached_leaf_begin) = usize::MAX;
    *fld::<usize>(p, L::BPlusTreeBase_m_cached_leaf_end) = usize::MAX;
    let leaf = p.add(LEAF_CACHE);
    *fld::<*const u8>(leaf, 0) = leaf_vt.add(0x10);
    *fld::<*mut u8>(leaf, L::BPlusTreeNode_m_tree) = p;
    construct_payload_first(leaf.add(16), leaf_vt, 0xa0, alloc);
}
pub(crate) const LEAF_CACHE: usize = 64;
pub(crate) const BPT_SIZE: usize = LEAF_CACHE + 16 + 8 + L::Array_SIZE;
const _: () = assert!(L::BPlusTreeObjKey_m_leaf_cache == LEAF_CACHE && L::BPlusTreeObjLink_m_leaf_cache == LEAF_CACHE);
const _: () = assert!(L::BPlusTreeObjKey_LeafNode_ARRAY_BASE == 24);

#[inline]
pub(crate) unsafe fn bptree_size(t: *const u8) -> usize {
    *fld::<usize>(t, L::BPlusTreeBase_m_size)
}
/// `m_root->bptree_traverse(func)`
#[inline]
unsafe fn bptree_traverse(t: *const u8, obj: *mut u8, cb: *const ()) {
    let root = *fld::<*mut u8>(t, L::BPlusTreeBase_m_root);
    let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, *const ()) -> bool =
        core::mem::transmute(vf(root, L::BPlusTreeNode_bptree_traverse_VSLOT));
    f(root, obj, cb);
}

/// `BPlusTree<ObjKey>::get_all()`: reserve `size()`, then collect every leaf.
pub(crate) unsafe fn bptree_get_all_objkey(t: *const u8) -> CxxVec<8> {
    let mut all = CxxVec::<8>::new();
    all.reserve_empty(bptree_size(t));
    bptree_traverse(t, (&raw mut all).cast(), get_all_objkey_cb as *const ());
    all
}

/// `BPlusTree<ObjKey>::get_all()` leaf callback: `push_back(leaf->get(i))`.
/// The leaf is `ArrayKeyNonNullable` (`bplustree.hpp:269`): keys are stored
/// as-is, without the `+1` that `ArrayKey` (scalar link columns) adds.
unsafe extern "C-unwind" fn get_all_objkey_cb(obj: *mut u8, node: *mut u8, _offset: usize) -> i32 {
    let v = &mut *(obj as *mut CxxVec<8>);
    let a = arr(node.add(24));
    for i in 0..a.size() {
        v.push(&objkey_bytes(a.get(i)));
    }
    0
}
/// `BPlusTree<ObjLink>::get_all()` leaf callback (`ArrayTypedLink::get`).
unsafe extern "C-unwind" fn get_all_objlink_cb(obj: *mut u8, node: *mut u8, _offset: usize) -> i32 {
    let v = &mut *(obj as *mut CxxVec<16>);
    let a = arr(node.add(24));
    let sz = a.size() >> 1;
    for i in 0..sz {
        v.push(&typed_link_at(a, i));
    }
    0
}
/// `ArrayTypedLink::get(ndx)` (inline) on its `Array` base.
#[inline]
unsafe fn typed_link_at(a: ArrayPtr, ndx: usize) -> [u8; 16] {
    let n = ndx << 1;
    let tk = (a.get(n).wrapping_sub(1) as u32) & 0x7fff_ffff;
    let key = a.get(n + 1).wrapping_sub(1);
    objlink_bytes(key, tk)
}
/// `BPlusTree<Mixed>::for_all` leaf callback collecting typed links.
unsafe extern "C-unwind" fn for_all_mixed_cb(obj: *mut u8, node: *mut u8, _offset: usize) -> i32 {
    let v = &mut *(obj as *mut CxxVec<16>);
    let am = node.add(16);
    let sz = arr(am.add(L::ArrayMixed_m_composite)).size();
    for i in 0..sz {
        let mut m = Mixed::NULL;
        array_mixed_get((&raw mut m).cast(), am, i);
        if mixed_is_typed_link(&m) {
            v.push(&mixed_link_bytes(&m));
        }
    }
    0
}

struct Ctx {
    alloc: *const u8,
    origin_table: *mut u8,
    state: *mut u8,
}

/// `void ClusterTree::remove_all_links(CascadeState&)`
#[export_name = "_ZN5realm11ClusterTree16remove_all_linksERNS_12CascadeStateE"]
pub unsafe extern "C-unwind" fn tree_remove_all_links(this: *mut u8, state: *mut u8) {
    let mut ctx = Ctx { alloc: ct_alloc(this), origin_table: ct_owner(this), state };
    tree_traverse(this, (&raw mut ctx).cast(), per_cluster as *const ());
    table_remove_recursive(Table::from_ptr(ct_owner(this)), &mut *state.cast());
}

/// The per-cluster lambda: `m_owner->for_each_and_every_column(remove_link_from_column)`.
unsafe extern "C-unwind" fn per_cluster(obj: *mut u8, cluster: *const u8) -> i32 {
    let ctx = &*(obj as *const Ctx);
    let cols = ctx.origin_table.add(TABLE_M_LEAF_NDX2COLKEY);
    let mut p = *fld::<*const i64>(cols, 0);
    let end = *fld::<*const i64>(cols, 8);
    while p != end {
        let col_key = *p;
        if col_key != L::ColKey_null_value {
            remove_link_from_column(ctx, cluster, col_key);
        }
        p = p.add(1);
    }
    0
}

unsafe fn remove_link_from_column(ctx: &Ctx, cluster: *const u8, col_key: i64) {
    if table_links_to_self(Table::from_ptr(ctx.origin_table), col_key) {
        return;
    }
    let col_type = ((col_key as u64) >> 16) & 0x3f;
    let alloc = ctx.alloc;
    let state = ctx.state;
    if col_key & ATTR_COLLECTION != 0 {
        // ArrayInteger values(alloc);
        let mut vbuf = [0u64; L::ArrayInteger_SIZE / 8];
        let values = vbuf.as_mut_ptr().cast::<u8>();
        let vt = (&raw const ARRAY_INTEGER_VTABLE).cast::<u8>();
        *fld::<*const u8>(values, 0) = vt.add(L::ArrayInteger_VT_NODE);
        *fld::<*const u8>(values, PARENT_BASE) = vt.add(L::ArrayInteger_VT_PARENT);
        *fld::<*const u8>(values, 0x70) = vt.add(L::ArrayInteger_VT_PAYLOAD);
        *fld::<*const u8>(values, L::Array_m_alloc) = alloc;
        let _vd = Dtor { p: values, d: array_integer_d1 };
        cluster_init_leaf(cluster, col_key, values.add(0x70));
        let sz = arr(values).size();

        for i in 0..sz {
            let r = arr(values).get_as_ref(i);
            if r == 0 {
                continue;
            }
            let origin_key = get_real_key(cluster, i);
            if col_key & ATTR_LIST_OR_SET != 0 {
                if col_type == COL_TYPE_LINK {
                    let mut tb = [0u64; BPT_SIZE / 8];
                    let links = tb.as_mut_ptr().cast::<u8>();
                    construct_bptree(
                        links,
                        (&raw const BPT_OBJKEY_VTABLE).cast(),
                        (&raw const BPT_OBJKEY_LEAF_VTABLE).cast(),
                        alloc,
                    );
                    let _td = Dtor { p: links, d: bptree_objkey_d1 };
                    bptree_init_from_ref(TreeRef::from_ptr(links), r);
                    if bptree_size(links) > 0 {
                        let mut all = CxxVec::<8>::new();
                        all.reserve_empty(bptree_size(links));
                        bptree_traverse(links, (&raw mut all).cast(), get_all_objkey_cb as *const ());
                        let table = cluster_node_get_owning_table(cluster);
                        cluster_remove_backlinks_keys(table, origin_key, col_key, all.ptr(), state);
                    }
                } else if col_type == COL_TYPE_TYPEDLINK {
                    let mut tb = [0u64; BPT_SIZE / 8];
                    let links = tb.as_mut_ptr().cast::<u8>();
                    construct_bptree(
                        links,
                        crate::cluster::vt_bpt_objlink().0,
                        crate::cluster::vt_bpt_objlink().1,
                        alloc,
                    );
                    let _td = Dtor { p: links, d: bptree_objlink_d1 };
                    bptree_init_from_ref(TreeRef::from_ptr(links), r);
                    if bptree_size(links) > 0 {
                        let mut all = CxxVec::<16>::new();
                        all.reserve_empty(bptree_size(links));
                        bptree_traverse(links, (&raw mut all).cast(), get_all_objlink_cb as *const ());
                        let table = cluster_node_get_owning_table(cluster);
                        cluster_remove_backlinks_links(table, origin_key, col_key, all.ptr(), state);
                    }
                } else if col_type == COL_TYPE_MIXED {
                    let mut tb = [0u64; L::BPlusTreeMixed_SIZE / 8];
                    let mix_arr = tb.as_mut_ptr().cast::<u8>();
                    realm_rs_bpt_mixed_c1(mix_arr, alloc);
                    let _td = Dtor { p: mix_arr, d: realm_rs_bpt_mixed_d1 };
                    bptree_init_from_ref(TreeRef::from_ptr(mix_arr), r);
                    let msz = bptree_size(mix_arr);
                    let mut links = CxxVec::<16>::new();
                    for j in 0..msz {
                        let mut m = Mixed::NULL;
                        realm_rs_bpt_mixed_get(&mut m, mix_arr, j);
                        if mixed_is_typed_link(&m) {
                            links.push(&mixed_link_bytes(&m));
                        }
                    }
                    if links.len() != 0 {
                        let table = cluster_node_get_owning_table(cluster);
                        cluster_remove_backlinks_links(table, origin_key, col_key, links.ptr(), state);
                    }
                }
            } else if col_key & ATTR_DICTIONARY != 0 {
                let mut links = CxxVec::<16>::new();
                let mut top = stack_array(alloc);
                let top_p = top.ptr();
                top_p.set_parent(values.add(PARENT_BASE), i);
                top_p.init_from_parent();
                let mut tb = [0u64; L::BPlusTreeMixed_SIZE / 8];
                let dvals = tb.as_mut_ptr().cast::<u8>();
                realm_rs_bpt_mixed_c1(dvals, alloc);
                let _td = Dtor { p: dvals, d: realm_rs_bpt_mixed_d1 };
                // BPlusTreeBase::set_parent (inline); m_root is still null.
                *fld::<*mut u8>(dvals, L::BPlusTreeBase_m_parent) = top_p.0.add(PARENT_BASE);
                *fld::<usize>(dvals, L::BPlusTreeBase_m_ndx_in_parent) = 1;
                // BPlusTreeBase::init_from_parent (inline)
                let r2 = parent_get_child_ref(top_p.0.add(PARENT_BASE), 1);
                if r2 != 0 {
                    bptree_init_from_ref(TreeRef::from_ptr(dvals), r2);
                }
                bptree_traverse(dvals, (&raw mut links).cast(), for_all_mixed_cb as *const ());
                if links.len() > 0 {
                    let table = cluster_node_get_owning_table(cluster);
                    cluster_remove_backlinks_links(table, origin_key, col_key, links.ptr(), state);
                }
            }
        }
    } else if col_type == COL_TYPE_LINK {
        let mut buf = [0u64; (8 + L::Array_SIZE) / 8];
        let values = buf.as_mut_ptr().cast::<u8>();
        construct_payload_first(values, (&raw const ARRAY_KEY_VTABLE).cast(), 0x10, alloc);
        let _vd = Dtor { p: values, d: array_key_d1 };
        cluster_init_leaf(cluster, col_key, values);
        let a = arr(values.add(8));
        let sz = a.size();
        for i in 0..sz {
            let key = a.get(i).wrapping_sub(1);
            if key != NULL_KEY {
                let one = CxxVec::<8>::one(&objkey_bytes(key));
                let table = cluster_node_get_owning_table(cluster);
                cluster_remove_backlinks_keys(table, get_real_key(cluster, i), col_key, one.ptr(), state);
            }
        }
    } else if col_type == COL_TYPE_TYPEDLINK {
        let mut buf = [0u64; (8 + L::Array_SIZE) / 8];
        let values = buf.as_mut_ptr().cast::<u8>();
        construct_payload_first(values, crate::cluster::vt_typed_link(), 0x10, alloc);
        let _vd = Dtor { p: values, d: array_typed_link_d1 };
        cluster_init_leaf(cluster, col_key, values);
        let a = arr(values.add(8));
        let sz = a.size() >> 1;
        for i in 0..sz {
            let link = typed_link_at(a, i);
            let tk = u32::from_ne_bytes([link[8], link[9], link[10], link[11]]);
            let key = i64::from_ne_bytes(link[..8].try_into().unwrap());
            if tk != TABLE_KEY_NULL && key != NULL_KEY {
                let one = CxxVec::<16>::one(&link);
                let table = cluster_node_get_owning_table(cluster);
                cluster_remove_backlinks_links(table, get_real_key(cluster, i), col_key, one.ptr(), state);
            }
        }
    } else if col_type == COL_TYPE_MIXED {
        let mut buf = [0u64; L::ArrayMixed_SIZE / 8];
        let values = buf.as_mut_ptr().cast::<u8>();
        array_mixed_c1(values, alloc);
        let _vd = Dtor { p: values, d: array_mixed_d1 };
        cluster_init_leaf(cluster, col_key, values);
        let sz = arr(values.add(L::ArrayMixed_m_composite)).size();
        for i in 0..sz {
            let mut m = Mixed::NULL;
            array_mixed_get((&raw mut m).cast(), values, i);
            if mixed_is_typed_link(&m) {
                let one = CxxVec::<16>::one(&mixed_link_bytes(&m));
                let table = cluster_node_get_owning_table(cluster);
                cluster_remove_backlinks_links(table, get_real_key(cluster, i), col_key, one.ptr(), state);
            }
        }
    } else if col_type == COL_TYPE_BACKLINK {
        let mut buf = [0u64; (8 + L::Array_SIZE) / 8];
        let values = buf.as_mut_ptr().cast::<u8>();
        construct_payload_first(values, (&raw const ARRAY_BACKLINK_VTABLE).cast(), 0x10, alloc);
        let _vd = Dtor { p: values, d: array_backlink_d1 };
        cluster_init_leaf(cluster, col_key, values);
        let a = arr(values.add(8));
        a.set_parent(as_parent(cluster.cast_mut()), ((col_key as u64 & 0xffff) as usize) + 1);
        let sz = a.size();
        for i in 0..sz {
            array_backlink_nullify_fwd_links(values, i, state.cast());
        }
    }
}
