//! `LinksToNode<Equal>::find_first_local`, `LinksToNode<NotEqual>::
//! find_first_local` and the inline `LinksToNodeBase::get_ref` (emitted out
//! of line by query_engine.o).
//!
//! The C++ builds its `Array`, `BPlusTree<Mixed>` and `BPlusTree<ObjKey>`
//! locals on the stack: no heap traffic beyond what `init_from_ref` does for
//! inner nodes, which the out-of-line calls here repeat exactly.

use crate::bplustree::TreeRef;
use crate::table::Table;
use super::*;
use crate::cluster_tree::links::{construct_bptree, BPT_SIZE, LEAF_CACHE};
use crate::dictionary::tree;
use crate::bpt::Tree;
use crate::lst::key::KeyE;
use crate::table::columns::get_opposite_table as table_get_opposite_table;

const LT_TARGET_KEYS: usize = L::LinksToNodeBase_m_target_keys;
const LT_LIST: usize = L::LinksToNodeBase_m_list;
const LT_LINKLIST: usize = L::LinksToNodeBase_m_linklist;
/// `ArrayKey` and `ArrayList` keep their `Array` after the payload vptr.
const PAYLOAD_ARRAY: usize = 8;
const LT_LIST_ENGAGED: usize = 0x100;
const _: () = assert!(LT_TARGET_KEYS == 112 && LT_LIST == 136 && LT_LINKLIST == 264 && L::LinksToNodeBase_SIZE == 400);
const _: () = assert!(LT_LIST + PAYLOAD_ARRAY + L::Array_SIZE == LT_LIST_ENGAGED);
const _: () = assert!(L::Table_m_key == 0x398 && L::BPlusTreeMixed_SIZE % 8 == 0);

/// The `BPlusTree<ObjKey>` leaf: `ArrayKeyNonNullable`, its `Array` 24 bytes
/// into the leaf node.
const OBJKEY_LEAF_ARRAY: usize = L::BPlusTreeObjKey_LeafNode_ARRAY_BASE;

extern "C-unwind" {
    #[link_name = "_ZN5realm9BPlusTreeINS_6ObjKeyEED1Ev"]
    fn bptree_objkey_d1(this: *mut u8);
    // collection.rs weak thunks (collection.o is the first definer).
    fn realm_rs_bpt_mixed_c1(this: *mut u8, alloc: *const u8);
    fn realm_rs_bpt_mixed_d1(this: *mut u8);
}
extern "C" {
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEEE"]
    static BPT_OBJKEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeE"]
    static BPT_OBJKEY_LEAF_VTABLE: [*const u8; 0];
}

/// # Safety
///
/// `this` points to a live `LinksToNodeBase` that outlives `'a`.
#[inline]
unsafe fn target_keys<'a>(this: *const u8) -> &'a CxxVec<8> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        &*(this.add(LT_TARGET_KEYS) as *const CxxVec<8>)
    }
}
/// # Safety
///
/// `this` points to a live `LinksToNodeBase` with more than `i` target keys.
#[inline]
unsafe fn target_key(this: *const u8, i: usize) -> i64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(target_keys(this).begin, i * 8)
    }
}
/// # Safety
///
/// `this` points to a live `LinksToNodeBase`.
#[inline]
unsafe fn list_engaged(this: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd::<u8>(this, LT_LIST_ENGAGED) != 0
    }
}
#[inline]
fn list_array(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.wrapping_add(LT_LIST + PAYLOAD_ARRAY))
}

/// `ref_type LinksToNodeBase::get_ref(size_t i)`
///
/// # Safety
///
/// `this` points to a live `LinksToNodeBase` whose leaf is set; `i` is a row of it.
#[export_name = "_ZN5realm15LinksToNodeBase7get_refEm"]
pub unsafe extern "C-unwind" fn links_to_node_base_get_ref(this: *mut u8, i: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if list_engaged(this) {
            return list_array(this).get_as_ref(i);
        }
        ArrayPtr(this.add(LT_LINKLIST + PAYLOAD_ARRAY)).get_as_ref(i)
    }
}

const ATTR_COLLECTION_MASK: i64 = ATTR_COLLECTION;
const MT_WORDS: usize = L::BPlusTreeMixed_SIZE / 8;

/// `m_table->get_opposite_table(col)->get_key()`
///
/// # Safety
///
/// `this` points to a live `LinksToNodeBase` whose table is set.
unsafe fn opposite_table_key(this: *mut u8) -> u32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = const_table_ref_arrow(this.add(PN_TABLE).cast());
        let opp = table_get_opposite_table(Table::from_ptr(t), cond_col(this));
        let target = crate::table_ref::table_ref_arrow((&raw const opp).cast());
        rd::<u32>(target, L::Table_m_key)
    }
}

/// `Mixed(ObjLink(table_key, key))`: null unless both keys are valid.
fn mixed_link(table_key: u32, key: i64) -> Mixed {
    if table_key != L::TableKey_null_value && key != NULL_KEY {
        Mixed { m_type: super::mixed::MT_TYPED_LINK, _pad: 0, w: [key as u64, table_key as u64] }
    } else {
        Mixed { m_type: 0, _pad: 0, w: [0; 2] }
    }
}

/// Constructs `BPlusTree<Mixed>(alloc)` in `buf`, attaches it below `top`
/// (`set_parent(&top, 1)` + `init_from_parent()`), runs `f`, destroys it.
///
/// # Safety
///
/// `alloc` points to a live `Allocator`; `top` is a live array whose slot 1
/// holds the values tree's ref.
unsafe fn with_values<R>(buf: &mut [u64; MT_WORDS], alloc: *const u8, top: ArrayPtr, f: impl FnOnce(*mut u8) -> R) -> R {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = buf.as_mut_ptr().cast::<u8>();
        realm_rs_bpt_mixed_c1(t, alloc);
        struct D(*mut u8);
        impl Drop for D {
            fn drop(&mut self) {
                // SAFETY: `D` is made once the tree is built.
                unsafe { realm_rs_bpt_mixed_d1(self.0) }
            }
        }
        let _d = D(t);
        tree::set_parent(t, top.as_array_parent(), 1);
        tree::init_from_parent(t);
        f(t)
    }
}

/// `BPlusTree<ObjKey> links(alloc)` on the stack.
struct KeyTree([u64; BPT_SIZE / 8]);
impl KeyTree {
    /// # Safety
    ///
    /// `alloc` points to a live `Allocator`; the buffer must not move while the
    /// tree is live.
    unsafe fn construct(&mut self, alloc: *const u8) -> *mut u8 {
        // SAFETY: the caller's contract (see `# Safety`).
        unsafe {
            let p = self.0.as_mut_ptr().cast::<u8>();
            construct_bptree(p, (&raw const BPT_OBJKEY_VTABLE).cast(), (&raw const BPT_OBJKEY_LEAF_VTABLE).cast(), alloc);
            p
        }
    }
}
struct KeyTreeGuard(*mut u8);
impl Drop for KeyTreeGuard {
    fn drop(&mut self) {
        // SAFETY: a `KeyTreeGuard` is made only over a built `BPlusTree<ObjKey>`.
        unsafe { bptree_objkey_d1(self.0) }
    }
}
const _: () = assert!(BPT_SIZE % 8 == 0 && LEAF_CACHE == 64);

/// `BPlusTree<ObjKey>::find_first(key)`: per leaf, `Array::find_first`.
///
/// # Safety
///
/// `t` points to a live `BPlusTree<ObjKey>`.
unsafe fn objkey_find_first(t: *const u8, key: i64) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        #[repr(C)]
        struct Cap {
            result: usize,
            key: i64,
        }
        /// # Safety
        ///
        /// `obj` points to the traversal's capture and `node` to a live leaf of the
        /// tree.
        unsafe extern "C-unwind" fn cb(obj: *mut u8, node: *mut u8, offset: usize) -> u32 {
            // SAFETY: the caller's contract (see `# Safety`).
            unsafe {
                let c = &mut *(obj as *mut Cap);
                let a = ArrayPtr(node.add(OBJKEY_LEAF_ARRAY));
                let sz = a.size();
                let i = a.find_first(c.key, 0, sz);
                if i < sz {
                    c.result = i + offset;
                    return tree::STOP;
                }
                tree::ADVANCE
            }
        }
        let mut c = Cap { result: NPOS, key };
        tree::traverse(t, (&raw mut c).cast(), cb as *const u8);
        c.result
    }
}

/// `size_t LinksToNode<Equal>::find_first_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `LinksToNode` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm11LinksToNodeINS_5EqualEE16find_first_localEmm"]
pub unsafe extern "C-unwind" fn links_to_node_equal_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let col = cond_col(this);
        let nkeys = target_keys(this).len();
        if col & ATTR_COLLECTION_MASK != 0 {
            let alloc = table_alloc(table_ptr(this));
            if col & ATTR_DICTIONARY != 0 {
                let target_table_key = opposite_table_key(this);
                let mut top = crate::abi::array::stack_array(alloc);
                let tp = top.ptr();
                for i in start..end {
                    let r = links_to_node_base_get_ref(this, i);
                    if r != 0 {
                        tp.init_from_ref(r);
                        let mut buf = [0u64; MT_WORDS];
                        let found = with_values(&mut buf, alloc, tp, |values| {
                            for k in 0..nkeys {
                                let link = mixed_link(target_table_key, target_key(this, k));
                                if tree::mixed_find_first(values, link) != NPOS {
                                    return true;
                                }
                            }
                            false
                        });
                        if found {
                            return i;
                        }
                    }
                }
            } else {
                // LinkLists never contain null
                if target_key(this, 0) == NULL_KEY && nkeys == 1 && start != end {
                    return NPOS;
                }
                let mut kt = KeyTree([0; BPT_SIZE / 8]);
                let links = kt.construct(alloc);
                let _g = KeyTreeGuard(links);
                for i in start..end {
                    let r = links_to_node_base_get_ref(this, i);
                    if r != 0 {
                        bptree_init_from_ref(TreeRef::from_ptr(links), r);
                        for k in 0..nkeys {
                            let key = target_key(this, k);
                            if key != NULL_KEY && objkey_find_first(links, key) != NPOS {
                                return i;
                            }
                        }
                    }
                }
            }
        } else if list_engaged(this) {
            for k in 0..nkeys {
                // ArrayKey::find_first: keys are stored +1.
                let key = target_key(this, k);
                let pos = list_array(this).find_first(key.wrapping_add(1), start, end);
                if pos != NPOS {
                    return pos;
                }
            }
        }
        NPOS
    }
}

/// `size_t LinksToNode<NotEqual>::find_first_local(size_t start, size_t end)`
///
/// # Safety
///
/// `this` points to a live `LinksToNode` whose cluster is set, and
/// `start <= end` lie within the cluster.
#[export_name = "_ZN5realm11LinksToNodeINS_8NotEqualEE16find_first_localEmm"]
pub unsafe extern "C-unwind" fn links_to_node_not_equal_find_first_local(this: *mut u8, start: usize, end: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let key = target_key(this, 0);
        let col = cond_col(this);
        if col & ATTR_COLLECTION_MASK != 0 {
            let alloc = table_alloc(table_ptr(this));
            if col & ATTR_DICTIONARY != 0 {
                let target_table_key = opposite_table_key(this);
                let mut top = crate::abi::array::stack_array(alloc);
                let tp = top.ptr();
                for i in start..end {
                    let r = links_to_node_base_get_ref(this, i);
                    if r != 0 {
                        tp.init_from_ref(r);
                        let mut buf = [0u64; MT_WORDS];
                        let link = mixed_link(target_table_key, key);
                        let found = with_values(&mut buf, alloc, tp, |values| mixed_any_differs(values, &link));
                        if found {
                            return i;
                        }
                    }
                }
            } else {
                let mut kt = KeyTree([0; BPT_SIZE / 8]);
                let links = kt.construct(alloc);
                let _g = KeyTreeGuard(links);
                for i in start..end {
                    let r = links_to_node_base_get_ref(this, i);
                    if r != 0 {
                        bptree_init_from_ref(TreeRef::from_ptr(links), r);
                        let sz = rd::<usize>(links, L::BPlusTreeBase_m_size);
                        for j in 0..sz {
                            if Tree::<KeyE>::from_ptr(links).get(j) != key {
                                return i;
                            }
                        }
                    }
                }
            }
        } else if list_engaged(this) {
            for i in start..end {
                // ArrayKey::get: stored value - 1.
                if list_array(this).get(i).wrapping_sub(1) != key {
                    return i;
                }
            }
        }
        NPOS
    }
}

/// `values.for_all([&](const Mixed& val) { if (val != link) found = true;
/// return !found; })`
///
/// # Safety
///
/// `values` points to a live `BPlusTree<Mixed>`.
unsafe fn mixed_any_differs(values: *const u8, link: &Mixed) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        #[repr(C)]
        struct Cap {
            found: bool,
            link: *const Mixed,
        }
        /// # Safety
        ///
        /// `obj` points to the traversal's capture and `node` to a live leaf of the
        /// tree.
        unsafe extern "C-unwind" fn cb(obj: *mut u8, node: *mut u8, _offset: usize) -> u32 {
            // SAFETY: the caller's contract (see `# Safety`).
            unsafe {
                let c = &mut *(obj as *mut Cap);
                let leaf = tree::mixed_leaf(node);
                let sz = tree::mixed_leaf_size(leaf);
                for i in 0..sz {
                    let val = tree::mixed_leaf_get(leaf, i);
                    if crate::mixed::compare(&val, c.link) != 0 {
                        c.found = true;
                    }
                    if c.found {
                        return tree::STOP;
                    }
                }
                tree::ADVANCE
            }
        }
        let mut c = Cap { found: false, link };
        tree::traverse(values, (&raw mut c).cast(), cb as *const u8);
        c.found
    }
}
