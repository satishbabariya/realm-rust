//! `object-store/impl/collection_change_builder.cpp`:
//! `_impl::CollectionChangeBuilder`, a `CollectionChangeSet` (0xe8 bytes)
//! plus `bool m_track_columns` (0xe8), 0xf0 bytes:
//!
//! | offset | member |
//! |---|---|
//! | 0x00 | `IndexSet deletions` |
//! | 0x18 | `IndexSet insertions` |
//! | 0x30 | `IndexSet modifications` |
//! | 0x48 | `IndexSet modifications_new` |
//! | 0x60 | `std::vector<Move> moves` |
//! | 0x78 | `bool collection_root_was_deleted` |
//! | 0x79 | `bool collection_was_cleared` |
//! | 0x80 | `std::unordered_map<int64_t, IndexSet> columns` |
//! | 0xb8 | `std::set<StableIndex> paths` |
//!
//! Every `IndexSet` operation goes through the ported `IndexSet` members.
//! The heap work this unit inlines is mirrored as libstdc++ does it: vector
//! growth, the `columns` hash table (no cached hash, 40-byte nodes),
//! `merge`'s `unordered_set<int64_t>` (16-byte nodes), `std::sort`
//! (introsort, element by element, so equal keys end up where the oracle
//! puts them) and the move assignments of `*this = std::move(c)` and
//! `c = {}`.
//!
//! Release build: `verify()` is empty and the `REALM_ASSERT`s compile out.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::hashtable as ht;
use super::index_set::{
    index_set_add, index_set_add_set, index_set_add_shifted, index_set_add_shifted_by, index_set_clear,
    index_set_contains, index_set_copy_construct, index_set_count, index_set_destroy, index_set_erase_at,
    index_set_erase_at_set, index_set_erase_or_unshift, index_set_for_each_range, index_set_insert_at,
    index_set_insert_at_set, index_set_is_empty, index_set_move_assign, index_set_move_construct, index_set_remove,
    index_set_remove_set, index_set_set, index_set_shift, index_set_shift_for_insert_at,
    index_set_shift_for_insert_at_set, index_set_unshift, RawVec, Set as IndexSet,
};
use crate::cxx::{operator_delete, operator_new};
use core::ptr::null_mut;

pub(crate) const DELETIONS: usize = 0x00;
pub(crate) const INSERTIONS: usize = 0x18;
pub(crate) const MODIFICATIONS: usize = 0x30;
pub(crate) const MODIFICATIONS_NEW: usize = 0x48;
pub(crate) const MOVES: usize = 0x60;
pub(crate) const ROOT_WAS_DELETED: usize = 0x78;
pub(crate) const WAS_CLEARED: usize = 0x79;
pub(crate) const COLUMNS: usize = 0x80;
const PATHS: usize = 0xb8;
const TRACK_COLUMNS: usize = 0xe8;
/// `sizeof(CollectionChangeSet)`
pub(crate) const CCS_SIZE: usize = 0xe8;

const NPOS: usize = usize::MAX;

/// `CollectionChangeSet::Move`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Move {
    from: usize,
    to: usize,
}
const _: () = assert!(core::mem::size_of::<Move>() == 16);

type Moves = RawVec<Move>;

/// `unordered_map<int64_t, IndexSet>`: `next`, key, `IndexSet`.
struct ColumnsMap;
impl ht::Kind for ColumnsMap {
    const NODE_SIZE: usize = 0x28;
    const CACHED: bool = false;
    /// # Safety
    ///
    /// `n` points to a live `columns` node whose `IndexSet` is not used again.
    unsafe fn destroy_value(n: *mut u8) {
        // SAFETY: the caller guarantees a live node; its IndexSet is at +0x10.
        unsafe {
            index_set_destroy(n.add(0x10).cast());
        }
    }
}
/// # Safety
///
/// `n` points to a fresh `columns` node (at least 0x28 bytes).
unsafe fn init_index_set(n: *mut u8) {
    // SAFETY: the node's IndexSet slot at +0x10 is 24 writable bytes; zero is an empty IndexSet.
    unsafe {
        core::ptr::write_bytes(n.add(0x10), 0, 24);
    }
}

/// `unordered_set<int64_t>`: `next`, key.
struct KeySet;
impl ht::Kind for KeySet {
    const NODE_SIZE: usize = 0x10;
    const CACHED: bool = false;
}

/// The address of the `IndexSet` member at `off` (computing it reads nothing).
#[inline]
fn set(this: *mut u8, off: usize) -> *mut IndexSet {
    this.wrapping_add(off).cast()
}
/// The address of the `moves` member.
#[inline]
fn moves(this: *mut u8) -> *mut Moves {
    this.wrapping_add(MOVES).cast()
}
/// The address of the `bool` member at `off`.
#[inline]
fn flag(this: *mut u8, off: usize) -> *mut bool {
    this.wrapping_add(off).cast()
}

/// `columns[col]`
///
/// # Safety
///
/// `map` points to a live `columns` hash table.
unsafe fn column(map: *mut u8, col: u64) -> *mut IndexSet {
    // SAFETY: the caller guarantees a live table; map_index returns a node whose IndexSet is at +0x10.
    unsafe {
        ht::map_index::<ColumnsMap>(map, col, init_index_set).add(0x10).cast()
    }
}

// ---------------------------------------------------------------------------
// std::set<StableIndex> paths (40-byte nodes, trivially destructible values)
// ---------------------------------------------------------------------------

const RB_HEADER: usize = 8;
const RB_ROOT: usize = 0x10;
const RB_LEFTMOST: usize = 0x18;
const RB_RIGHTMOST: usize = 0x20;
const RB_COUNT: usize = 0x28;
const RB_NODE_PARENT: usize = 8;
const RB_NODE_LEFT: usize = 0x10;
const RB_NODE_RIGHT: usize = 0x18;
const RB_NODE_SIZE: usize = 0x28;

/// # Safety
///
/// `t` points to writable `std::set<StableIndex>` storage whose old nodes (if any) are already freed or owned elsewhere.
unsafe fn rb_reset(t: *mut u8) {
    // SAFETY: the caller guarantees the header fields are writable.
    unsafe {
        *(t.add(RB_HEADER) as *mut i32) = 0;
        *(t.add(RB_ROOT) as *mut *mut u8) = null_mut();
        *(t.add(RB_LEFTMOST) as *mut *mut u8) = t.add(RB_HEADER);
        *(t.add(RB_RIGHTMOST) as *mut *mut u8) = t.add(RB_HEADER);
        *(t.add(RB_COUNT) as *mut usize) = 0;
    }
}

/// `_M_erase(x)`: the right subtree, then this node, walking left.
///
/// # Safety
///
/// `x` is null or the root of a `paths` subtree whose nodes this call frees; nothing uses them afterwards.
unsafe fn rb_erase(mut x: *mut u8) {
    // SAFETY: the caller guarantees a valid subtree of 40-byte nodes.
    unsafe {
        while !x.is_null() {
            rb_erase(*(x.add(RB_NODE_RIGHT) as *const *mut u8));
            let y = *(x.add(RB_NODE_LEFT) as *const *mut u8);
            operator_delete(x, RB_NODE_SIZE);
            x = y;
        }
    }
}

/// `std::set` move assignment (equal allocators): `clear()`, then the
/// source's tree is taken over.
///
/// # Safety
///
/// `t` and `src` point to distinct live `std::set<StableIndex>`s.
unsafe fn rb_move_assign(t: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees both trees are live and distinct.
    unsafe {
        rb_erase(*(t.add(RB_ROOT) as *const *mut u8));
        rb_reset(t);
        let root = *(src.add(RB_ROOT) as *const *mut u8);
        if !root.is_null() {
            *(t.add(RB_HEADER) as *mut i32) = *(src.add(RB_HEADER) as *const i32);
            *(t.add(RB_ROOT) as *mut *mut u8) = root;
            *(t.add(RB_LEFTMOST) as *mut *mut u8) = *(src.add(RB_LEFTMOST) as *const *mut u8);
            *(t.add(RB_RIGHTMOST) as *mut *mut u8) = *(src.add(RB_RIGHTMOST) as *const *mut u8);
            *(root.add(RB_NODE_PARENT) as *mut *mut u8) = t.add(RB_HEADER);
            *(t.add(RB_COUNT) as *mut usize) = *(src.add(RB_COUNT) as *const usize);
            rb_reset(src);
        }
    }
}

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_decrement(x: *mut u8) -> *mut u8;
}
/// Where a `paths` node keeps its `StableIndex`.
const RB_NODE_VALUE: usize = 0x20;

/// `StableIndex::operator<`: the left operand's `m_is_column` picks the
/// column index or the salt.
fn stable_index_less(a: u64, b: u64) -> bool {
    if a & 0xff != 0 {
        // int16_t m_col_index
        ((a >> 16) as u16 as i16) < ((b >> 16) as u16 as i16)
    } else {
        // int32_t m_salt
        ((a >> 32) as u32 as i32) < ((b >> 32) as u32 as i32)
    }
}

/// `changes->paths.insert(index)`: `_M_insert_unique` (`_M_get_insert_unique_pos`,
/// then a 40-byte node linked by `_Rb_tree_insert_and_rebalance`).
///
/// # Safety
///
/// `this` points to a live `CollectionChangeSet`.
pub(super) unsafe fn paths_insert(this: *mut u8, v: u64) {
    // SAFETY: the caller guarantees a live change set; `paths` is a valid tree.
    unsafe {
        let t = this.add(PATHS);
        let header = t.add(RB_HEADER);
        let mut x = *(t.add(RB_ROOT) as *const *mut u8);
        let mut y = header;
        let mut comp = true;
        while !x.is_null() {
            y = x;
            comp = stable_index_less(v, *(x.add(RB_NODE_VALUE) as *const u64));
            x = *(x.add(if comp { RB_NODE_LEFT } else { RB_NODE_RIGHT }) as *const *mut u8);
        }
        let mut j = y;
        if comp {
            if j != *(t.add(RB_LEFTMOST) as *const *mut u8) {
                j = rb_decrement(j);
            } else {
                j = null_mut();
            }
        }
        if !j.is_null() && !stable_index_less(*(j.add(RB_NODE_VALUE) as *const u64), v) {
            return; // already present
        }
        // _M_insert_(x = 0, p = y, v)
        let insert_left = y == header || stable_index_less(v, *(y.add(RB_NODE_VALUE) as *const u64));
        let z = operator_new(RB_NODE_SIZE);
        *(z.add(RB_NODE_VALUE) as *mut u64) = v;
        rb_insert_and_rebalance(insert_left, z, y, header);
        *(t.add(RB_COUNT) as *mut usize) += 1;
    }
}

// ---------------------------------------------------------------------------
// CollectionChangeSet / CollectionChangeBuilder as whole objects
// ---------------------------------------------------------------------------

/// The `CollectionChangeSet` members after the aggregate fields: an empty
/// `columns` and `paths`.
///
/// # Safety
///
/// `this` points to change-set storage whose `columns` and `paths` are uninitialised.
unsafe fn init_tail(this: *mut u8) {
    // SAFETY: the caller guarantees writable storage of CCS_SIZE bytes.
    unsafe {
        ht::init(this.add(COLUMNS));
        rb_reset(this.add(PATHS));
    }
}

/// `~CollectionChangeSet()`: members in reverse order.
///
/// # Safety
///
/// `this` points to a live `CollectionChangeSet`; it is not used again.
pub(crate) unsafe fn ccs_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees a live change set that is destroyed once.
    unsafe {
        rb_erase(*(this.add(PATHS + RB_ROOT) as *const *mut u8));
        ht::destroy::<ColumnsMap>(this.add(COLUMNS));
        (*moves(this)).dealloc();
        index_set_destroy(set(this, MODIFICATIONS_NEW));
        index_set_destroy(set(this, MODIFICATIONS));
        index_set_destroy(set(this, INSERTIONS));
        index_set_destroy(set(this, DELETIONS));
    }
}

/// `_M_copy<false>(x, p)` of the `paths` tree: the node, its right subtree
/// (recursively), then down the left spine. A throw frees the partial copy.
///
/// # Safety
///
/// `x` is the non-null root of a live `paths` subtree; `p` is the parent to link the copy to.
unsafe fn rb_copy_subtree(mut x: *const u8, mut p: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees a valid source subtree.
    unsafe {
        /// # Safety
        ///
        /// `x` points to a live `paths` node.
        unsafe fn clone(x: *const u8) -> *mut u8 {
            // SAFETY: the caller guarantees a live node; the new node is 40 bytes.
            unsafe {
                let z = operator_new(RB_NODE_SIZE);
                *(z.add(0x20) as *mut u64) = *(x.add(0x20) as *const u64);
                *(z as *mut i32) = *(x as *const i32);
                *(z.add(RB_NODE_LEFT) as *mut *mut u8) = null_mut();
                *(z.add(RB_NODE_RIGHT) as *mut *mut u8) = null_mut();
                z
            }
        }
        let right = |n: *const u8| *(n.add(RB_NODE_RIGHT) as *const *const u8);
        let left = |n: *const u8| *(n.add(RB_NODE_LEFT) as *const *const u8);
        let top = clone(x);
        *(top.add(RB_NODE_PARENT) as *mut *mut u8) = p;
        let guard = super::object::OnUnwind(|| rb_erase(top));
        if !right(x).is_null() {
            *(top.add(RB_NODE_RIGHT) as *mut *mut u8) = rb_copy_subtree(right(x), top);
        }
        p = top;
        x = left(x);
        while !x.is_null() {
            let y = clone(x);
            *(p.add(RB_NODE_LEFT) as *mut *mut u8) = y;
            *(y.add(RB_NODE_PARENT) as *mut *mut u8) = p;
            if !right(x).is_null() {
                *(y.add(RB_NODE_RIGHT) as *mut *mut u8) = rb_copy_subtree(right(x), y);
            }
            p = y;
            x = left(x);
        }
        core::mem::forget(guard);
        top
    }
}

/// `std::set<StableIndex>(const set&)` into uninitialized storage.
///
/// # Safety
///
/// `t` points to uninitialised `std::set` storage; `src` points to a live `std::set<StableIndex>`.
unsafe fn rb_copy_construct(t: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        *(t.add(RB_ROOT) as *mut *mut u8) = null_mut();
        *(t.add(RB_HEADER) as *mut i32) = 0;
        *(t.add(RB_LEFTMOST) as *mut *mut u8) = t.add(RB_HEADER);
        *(t.add(RB_RIGHTMOST) as *mut *mut u8) = t.add(RB_HEADER);
        *(t.add(RB_COUNT) as *mut usize) = 0;
        let r = *(src.add(RB_ROOT) as *const *const u8);
        if r.is_null() {
            return;
        }
        let root = rb_copy_subtree(r, t.add(RB_HEADER));
        let mut m = root;
        while !(*(m.add(RB_NODE_LEFT) as *const *mut u8)).is_null() {
            m = *(m.add(RB_NODE_LEFT) as *const *mut u8);
        }
        *(t.add(RB_LEFTMOST) as *mut *mut u8) = m;
        let mut m = root;
        while !(*(m.add(RB_NODE_RIGHT) as *const *mut u8)).is_null() {
            m = *(m.add(RB_NODE_RIGHT) as *const *mut u8);
        }
        *(t.add(RB_RIGHTMOST) as *mut *mut u8) = m;
        *(t.add(RB_ROOT) as *mut *mut u8) = root;
        *(t.add(RB_COUNT) as *mut usize) = *(src.add(RB_COUNT) as *const usize);
    }
}

/// `std::set` move constructor into uninitialized storage.
///
/// # Safety
///
/// `t` points to uninitialised `std::set` storage; `src` points to a distinct live `std::set<StableIndex>`.
unsafe fn rb_move_construct(t: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        let root = *(src.add(RB_ROOT) as *const *mut u8);
        if root.is_null() {
            rb_reset(t);
            return;
        }
        *(t.add(RB_HEADER) as *mut i32) = *(src.add(RB_HEADER) as *const i32);
        *(t.add(RB_ROOT) as *mut *mut u8) = root;
        *(t.add(RB_LEFTMOST) as *mut *mut u8) = *(src.add(RB_LEFTMOST) as *const *mut u8);
        *(t.add(RB_RIGHTMOST) as *mut *mut u8) = *(src.add(RB_RIGHTMOST) as *const *mut u8);
        *(root.add(RB_NODE_PARENT) as *mut *mut u8) = t.add(RB_HEADER);
        *(t.add(RB_COUNT) as *mut usize) = *(src.add(RB_COUNT) as *const usize);
        *(src.add(RB_ROOT) as *mut *mut u8) = null_mut();
        *(src.add(RB_LEFTMOST) as *mut *mut u8) = src.add(RB_HEADER);
        *(src.add(RB_RIGHTMOST) as *mut *mut u8) = src.add(RB_HEADER);
        *(src.add(RB_COUNT) as *mut usize) = 0;
    }
}

/// A `columns` node's `IndexSet`, copied.
///
/// # Safety
///
/// `dst` points to a fresh `columns` node; `src` points to a live one.
unsafe fn copy_column(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees both nodes; their IndexSets are at +0x10.
    unsafe {
        index_set_copy_construct(dst.add(0x10).cast(), src.add(0x10).cast());
    }
}

/// `CollectionChangeSet(const CollectionChangeSet&)` into uninitialized
/// storage: members in order (the moves vector gets exactly its size); a
/// throw destroys the members already built.
///
/// # Safety
///
/// `this` points to uninitialised change-set storage; `src` points to a distinct live `CollectionChangeSet`.
pub(crate) unsafe fn ccs_copy_construct(this: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        let s = |off: usize| src.add(off) as *const IndexSet;
        index_set_copy_construct(set(this, DELETIONS), s(DELETIONS));
        let g0 = super::object::OnUnwind(|| index_set_destroy(set(this, DELETIONS)));
        index_set_copy_construct(set(this, INSERTIONS), s(INSERTIONS));
        let g1 = super::object::OnUnwind(|| index_set_destroy(set(this, INSERTIONS)));
        index_set_copy_construct(set(this, MODIFICATIONS), s(MODIFICATIONS));
        let g2 = super::object::OnUnwind(|| index_set_destroy(set(this, MODIFICATIONS)));
        index_set_copy_construct(set(this, MODIFICATIONS_NEW), s(MODIFICATIONS_NEW));
        let g3 = super::object::OnUnwind(|| index_set_destroy(set(this, MODIFICATIONS_NEW)));
        // std::vector<Move>(const vector&)
        let sm = &*(src.add(MOVES) as *const Moves);
        let bytes = sm.e as usize - sm.b as usize;
        moves(this).write(Moves::null());
        if bytes != 0 {
            let nb = operator_new(bytes) as *mut Move;
            core::ptr::copy(sm.b, nb, bytes / 16);
            *moves(this) = Moves { b: nb, e: nb.add(bytes / 16), c: nb.add(bytes / 16) };
        }
        let g4 = super::object::OnUnwind(|| (*moves(this)).dealloc());
        *flag(this, ROOT_WAS_DELETED) = *(src.add(ROOT_WAS_DELETED) as *const bool);
        *flag(this, WAS_CLEARED) = *(src.add(WAS_CLEARED) as *const bool);
        ht::copy_construct::<ColumnsMap>(this.add(COLUMNS), src.add(COLUMNS), copy_column);
        let g5 = super::object::OnUnwind(|| ht::destroy::<ColumnsMap>(this.add(COLUMNS)));
        rb_copy_construct(this.add(PATHS), src.add(PATHS));
        core::mem::forget((g0, g1, g2, g3, g4, g5));
    }
}

/// `CollectionChangeSet(CollectionChangeSet&&)` into uninitialized storage.
///
/// # Safety
///
/// `this` points to uninitialised change-set storage; `src` points to a distinct live `CollectionChangeSet`, left empty.
pub(crate) unsafe fn ccs_move_construct(this: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        index_set_move_construct(set(this, DELETIONS), set(src, DELETIONS));
        index_set_move_construct(set(this, INSERTIONS), set(src, INSERTIONS));
        index_set_move_construct(set(this, MODIFICATIONS), set(src, MODIFICATIONS));
        index_set_move_construct(set(this, MODIFICATIONS_NEW), set(src, MODIFICATIONS_NEW));
        moves(this).write(core::mem::replace(&mut *moves(src), Moves::null()));
        *flag(this, ROOT_WAS_DELETED) = *flag(src, ROOT_WAS_DELETED);
        *flag(this, WAS_CLEARED) = *flag(src, WAS_CLEARED);
        ht::move_construct::<ColumnsMap>(this.add(COLUMNS), src.add(COLUMNS));
        rb_move_construct(this.add(PATHS), src.add(PATHS));
    }
}

/// `CollectionChangeBuilder(const CollectionChangeBuilder&)`
///
/// # Safety
///
/// `this` points to uninitialised builder storage; `src` points to a distinct live `CollectionChangeBuilder`.
pub(super) unsafe fn builder_copy_construct(this: *mut u8, src: *const u8) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        ccs_copy_construct(this, src);
        *flag(this, TRACK_COLUMNS) = *(src.add(TRACK_COLUMNS) as *const bool);
    }
}

/// `CollectionChangeBuilder(CollectionChangeBuilder&&)`
///
/// # Safety
///
/// `this` points to uninitialised builder storage; `src` points to a distinct live `CollectionChangeBuilder`.
pub(super) unsafe fn builder_move_construct(this: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        ccs_move_construct(this, src);
        *flag(this, TRACK_COLUMNS) = *flag(src, TRACK_COLUMNS);
    }
}

/// `std::vector<Move>` move assignment: the old buffer is freed.
///
/// # Safety
///
/// `dst` and `src` point to distinct live `std::vector<Move>`s.
unsafe fn moves_move_assign(dst: *mut Moves, src: *mut Moves) {
    // SAFETY: the caller guarantees both vectors.
    unsafe {
        let mut old = core::mem::replace(&mut *dst, core::mem::replace(&mut *src, Moves::null()));
        old.dealloc();
    }
}

/// The defaulted `CollectionChangeBuilder& operator=(CollectionChangeBuilder&&)`:
/// each member in declaration order.
///
/// # Safety
///
/// `this` and `src` point to distinct live `CollectionChangeBuilder`s.
pub(super) unsafe fn builder_move_assign(this: *mut u8, src: *mut u8) {
    // SAFETY: the caller guarantees both builders.
    unsafe {
        index_set_move_assign(set(this, DELETIONS), set(src, DELETIONS));
        index_set_move_assign(set(this, INSERTIONS), set(src, INSERTIONS));
        index_set_move_assign(set(this, MODIFICATIONS), set(src, MODIFICATIONS));
        index_set_move_assign(set(this, MODIFICATIONS_NEW), set(src, MODIFICATIONS_NEW));
        moves_move_assign(moves(this), moves(src));
        *flag(this, ROOT_WAS_DELETED) = *flag(src, ROOT_WAS_DELETED);
        *flag(this, WAS_CLEARED) = *flag(src, WAS_CLEARED);
        ht::move_assign::<ColumnsMap>(this.add(COLUMNS), src.add(COLUMNS));
        rb_move_assign(this.add(PATHS), src.add(PATHS));
        *flag(this, TRACK_COLUMNS) = *flag(src, TRACK_COLUMNS);
    }
}

/// `CollectionChangeSet::empty()`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeSet`.
pub(super) unsafe fn ccs_empty(this: *mut u8) -> bool {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        index_set_is_empty(set(this, DELETIONS))
            && index_set_is_empty(set(this, INSERTIONS))
            && index_set_is_empty(set(this, MODIFICATIONS))
            && index_set_is_empty(set(this, MODIFICATIONS_NEW))
            && (*moves(this)).is_empty()
            && !*flag(this, ROOT_WAS_DELETED)
            && !*flag(this, WAS_CLEARED)
    }
}

/// `deletions`, `insertions` and `modifications` of a change set.
pub(super) fn ccs_sets(this: *mut u8) -> (*mut IndexSet, *mut IndexSet, *mut IndexSet) {
    (set(this, DELETIONS), set(this, INSERTIONS), set(this, MODIFICATIONS))
}
/// `moves.size()`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeSet`.
pub(super) unsafe fn ccs_moves_len(this: *mut u8) -> usize {
    // SAFETY: the caller guarantees a live change set.
    unsafe {
        (*moves(this)).len()
    }
}

/// A default-constructed builder (`CollectionChangeBuilder{}`).
///
/// # Safety
///
/// `this` points to uninitialised builder storage (0xf0 bytes).
pub(super) unsafe fn builder_default(this: *mut u8) {
    // SAFETY: the caller guarantees the storage; the empty arguments are local.
    unsafe {
        let mut empty = [IndexSet::null(), IndexSet::null(), IndexSet::null()];
        let mut mv = Moves::null();
        ccb_ctor(this, &mut empty[0], &mut empty[1], &mut empty[2], &mut mv, (false) as u32, (false) as u32);
    }
}

/// `c = {}`: a default-constructed temporary, move-assigned, then destroyed.
///
/// # Safety
///
/// `c` points to a live `CollectionChangeBuilder`.
pub(super) unsafe fn builder_assign_empty(c: *mut u8) {
    // SAFETY: the caller guarantees a live builder; `tmp` is local builder storage.
    unsafe {
        struct Temp([u64; 0xf0 / 8]);
        let mut tmp = Temp([0; 0xf0 / 8]);
        let tp: *mut u8 = tmp.0.as_mut_ptr().cast();
        builder_default(tp);
        builder_move_assign(c, tp);
        ccs_destroy(tp);
    }
}

// ---------------------------------------------------------------------------
// Exports
// ---------------------------------------------------------------------------

/// `CollectionChangeBuilder(IndexSet deletions, IndexSet insertions,
/// IndexSet modifications, std::vector<Move> moves, bool root_was_deleted,
/// bool collection_was_cleared)`. The by-value parameters are moved from;
/// the caller destroys them.
///
/// # Safety
///
/// `this` points to uninitialised builder storage; `deletions`, `insertions`,
/// `modifications` and `mv` point to live values that are moved from.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilderC1ENS_8IndexSetES2_S2_St6vectorINS_19CollectionChangeSet4MoveESaIS5_EEbb"]
pub unsafe extern "C-unwind" fn ccb_ctor(
    this: *mut u8,
    deletions: *mut IndexSet,
    insertions: *mut IndexSet,
    modifications: *mut IndexSet,
    mv: *mut Moves,
    root_was_deleted: u32,
    collection_was_cleared: u32,
) {
    // SAFETY: the caller guarantees all pointers.
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let root_was_deleted: bool = root_was_deleted as u8 != 0;
        let collection_was_cleared: bool = collection_was_cleared as u8 != 0;
        index_set_move_construct(set(this, DELETIONS), deletions);
        index_set_move_construct(set(this, INSERTIONS), insertions);
        index_set_move_construct(set(this, MODIFICATIONS), modifications);
        set(this, MODIFICATIONS_NEW).write(IndexSet::null());
        moves(this).write(core::mem::replace(&mut *mv, Moves::null()));
        *flag(this, ROOT_WAS_DELETED) = root_was_deleted;
        *flag(this, WAS_CLEARED) = collection_was_cleared;
        init_tail(this);
        *flag(this, TRACK_COLUMNS) = true;

        // The members are destroyed if an `add` below throws.
        struct Members(*mut u8);
        impl Drop for Members {
            fn drop(&mut self) {
                // SAFETY: the guard holds a constructed change set and runs only on unwind (forgotten on success).
                unsafe { ccs_destroy(self.0) }
            }
        }
        let members = Members(this);
        let m = &*moves(this);
        let mut p = m.b;
        while p != m.e {
            let mv = *p;
            index_set_add(set(this, DELETIONS), mv.from);
            index_set_add(set(this, INSERTIONS), mv.to);
            p = p.add(1);
        }
        core::mem::forget(members);
    }
}

/// Base-object constructor: identical.
///
/// # Safety
///
/// As [`ccb_ctor`].
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilderC2ENS_8IndexSetES2_S2_St6vectorINS_19CollectionChangeSet4MoveESaIS5_EEbb"]
pub unsafe extern "C-unwind" fn ccb_ctor_base(
    this: *mut u8,
    deletions: *mut IndexSet,
    insertions: *mut IndexSet,
    modifications: *mut IndexSet,
    mv: *mut Moves,
    root_was_deleted: u32,
    collection_was_cleared: u32,
) {
    // SAFETY: same contract.
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let root_was_deleted: bool = root_was_deleted as u8 != 0;
        let collection_was_cleared: bool = collection_was_cleared as u8 != 0;
        ccb_ctor(this, deletions, insertions, modifications, mv, (root_was_deleted) as u32, (collection_was_cleared) as u32)
    }
}

/// `void CollectionChangeBuilder::verify()`: empty in a release build.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder6verifyEv"]
pub extern "C" fn ccb_verify(_this: *mut u8) {}

/// `std::remove_if` + `erase` over `moves`, with a predicate that may change
/// the element (and anything else) before deciding: libstdc++'s
/// `__remove_if` (find the first match, then compact the rest).
///
/// # Safety
///
/// `v` points to a live `std::vector<Move>`.
unsafe fn moves_remove_if(v: *mut Moves, mut pred: impl FnMut(&mut Move) -> bool) {
    // SAFETY: the caller guarantees a live vector; `b..e` are initialised.
    unsafe {
        let b = (*v).b;
        let e = (*v).e;
        let mut first = b;
        while first != e && !pred(&mut *first) {
            first = first.add(1);
        }
        if first == e {
            return;
        }
        let mut result = first;
        first = first.add(1);
        while first != e {
            if !pred(&mut *first) {
                *result = *first;
                result = result.add(1);
            }
            first = first.add(1);
        }
        (*v).e = result;
    }
}

/// `moves.insert(end(moves), first, last)` (`_M_range_insert` at the end).
///
/// # Safety
///
/// `v` points to a live `std::vector<Move>`; `first..last` is a readable range
/// of `Move`s outside `v`'s buffer.
unsafe fn moves_append(v: *mut Moves, first: *const Move, last: *const Move) {
    // SAFETY: the caller guarantees the vector and the source range.
    unsafe {
        let n = last.offset_from(first) as usize;
        if n == 0 {
            return;
        }
        let s = &mut *v;
        if (s.c as usize - s.e as usize) / 16 >= n {
            core::ptr::copy_nonoverlapping(first, s.e, n);
            s.e = s.e.add(n);
            return;
        }
        const MAX: usize = isize::MAX as usize / 16;
        let size = s.len();
        if MAX - size < n {
            crate::query_engine::throw_length_error(c"vector::_M_range_insert".as_ptr().cast());
        }
        let mut len = size + size.max(n);
        if len < size || len > MAX {
            len = MAX;
        }
        let nb = operator_new(len * 16) as *mut Move;
        if size != 0 {
            core::ptr::copy_nonoverlapping(s.b, nb, size);
        }
        core::ptr::copy_nonoverlapping(first, nb.add(size), n);
        s.dealloc();
        s.b = nb;
        s.e = nb.add(size + n);
        s.c = nb.add(len);
    }
}

/// `void CollectionChangeBuilder::merge(CollectionChangeBuilder&& c)`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`; `c` points to a distinct live one.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder5mergeEOS1_"]
pub unsafe extern "C-unwind" fn ccb_merge(this: *mut u8, c: *mut u8) {
    // SAFETY: the caller guarantees both builders.
    unsafe {
        if ccs_empty(c) {
            return;
        }
        if ccs_empty(this) {
            builder_move_assign(this, c);
            return;
        }

        // `std::unordered_set<int64_t> col_keys`
        struct KeySetObj([u64; ht::TABLE_SIZE / 8]);
        impl Drop for KeySetObj {
            fn drop(&mut self) {
                // SAFETY: `ht::init` builds the key set right after the guard, before
                // anything can unwind; the guard runs once.
                unsafe { ht::destroy::<KeySet>(self.0.as_mut_ptr().cast()) }
            }
        }
        let mut col_keys = KeySetObj([0; ht::TABLE_SIZE / 8]);
        let keys: *mut u8 = col_keys.0.as_mut_ptr().cast();
        ht::init(keys);
        let track = *flag(this, TRACK_COLUMNS);
        if track {
            let mut n = ht::begin(this.add(COLUMNS));
            while !n.is_null() {
                ht::set_insert_k::<KeySet>(keys, ht::key(n));
                n = ht::next(n);
            }
            let mut n = ht::begin(c.add(COLUMNS));
            while !n.is_null() {
                ht::set_insert_k::<KeySet>(keys, ht::key(n));
                n = ht::next(n);
            }
        }

        // `for_each_col(f)`: `f(modifications, c.modifications)`, then each
        // tracked column. The two `operator[]` are arguments of one call: the
        // other builder's is evaluated first.
        let for_each_col = |f: &mut dyn FnMut(*mut IndexSet, *mut IndexSet)| {
            f(set(this, MODIFICATIONS), set(c, MODIFICATIONS));
            if track {
                let mut n = ht::begin(keys);
                while !n.is_null() {
                    let col = ht::key(n);
                    let other = column(c.add(COLUMNS), col);
                    let mine = column(this.add(COLUMNS), col);
                    f(mine, other);
                    n = ht::next(n);
                }
            }
        };

        let c_moves = moves(c);
        // First update any old moves
        if !(*c_moves).is_empty() || !index_set_is_empty(set(c, DELETIONS)) || !index_set_is_empty(set(c, INSERTIONS)) {
            moves_remove_if(moves(this), |old| {
                // Check if the moved row was moved again, and if so just update the destination
                let cm = &mut *c_moves;
                let mut it = cm.b;
                while it != cm.e && (*it).from != old.to {
                    it = it.add(1);
                }
                if it != cm.e {
                    let found = *it;
                    for_each_col(&mut |col, other| {
                        if index_set_contains(col, found.from) {
                            index_set_add(other, found.to);
                        }
                    });
                    old.to = (*it).to;
                    *it = *cm.e.sub(1);
                    cm.e = cm.e.sub(1);
                    return false;
                }
                // Check if the destination was deleted
                if index_set_contains(set(c, DELETIONS), old.to) {
                    return true;
                }
                // Update the destination to adjust for any new insertions and deletions
                old.to = index_set_shift(set(c, INSERTIONS), index_set_unshift(set(c, DELETIONS), old.to));
                false
            });
        }

        // Ignore new moves of rows which were previously inserted
        if !index_set_is_empty(set(this, INSERTIONS)) && !(*c_moves).is_empty() {
            moves_remove_if(c_moves, |m| index_set_contains(set(this, INSERTIONS), m.from));
        }

        // Ensure that any previously modified rows which were moved are still modified
        if !index_set_is_empty(set(this, MODIFICATIONS)) && !(*c_moves).is_empty() {
            let mut p = (*c_moves).b;
            while p != (*c_moves).e {
                let mv = *p;
                for_each_col(&mut |col, other| {
                    if index_set_contains(col, mv.from) {
                        index_set_add(other, mv.to);
                    }
                });
                p = p.add(1);
            }
        }

        // Update the source position of new moves to compensate for the changes
        // made in the old changeset
        if !index_set_is_empty(set(this, DELETIONS)) || !index_set_is_empty(set(this, INSERTIONS)) {
            let mut p = (*c_moves).b;
            while p != (*c_moves).e {
                (*p).from = index_set_shift(set(this, DELETIONS), index_set_unshift(set(this, INSERTIONS), (*p).from));
                p = p.add(1);
            }
        }

        moves_append(moves(this), (*c_moves).b, (*c_moves).e);

        // New deletion indices have been shifted by the insertions, so unshift
        // them before adding
        index_set_add_shifted_by(set(this, DELETIONS), set(this, INSERTIONS), set(c, DELETIONS));

        // Drop any inserted-then-deleted rows, then merge in new insertions
        index_set_erase_at_set(set(this, INSERTIONS), set(c, DELETIONS));
        index_set_insert_at_set(set(this, INSERTIONS), set(c, INSERTIONS));

        ccb_clean_up_stale_moves(this);

        for_each_col(&mut |col, other| {
            index_set_erase_at_set(col, set(c, DELETIONS));
            index_set_shift_for_insert_at_set(col, set(c, INSERTIONS));
            index_set_add_set(col, other);
        });
        if *flag(c, ROOT_WAS_DELETED) {
            *flag(this, ROOT_WAS_DELETED) = true;
        }
        *flag(this, WAS_CLEARED) = *flag(c, WAS_CLEARED);

        // `c = {};`
        builder_assign_empty(c);
        // `col_keys` is destroyed in place here (never `drop()` it: a table
        // using its single bucket points into itself).
    }
}

/// `void CollectionChangeBuilder::clean_up_stale_moves()`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder20clean_up_stale_movesEv"]
pub unsafe extern "C-unwind" fn ccb_clean_up_stale_moves(this: *mut u8) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        moves_remove_if(moves(this), |m| {
            if m.from.wrapping_sub(index_set_count(set(this, DELETIONS), 0, m.from))
                != m.to.wrapping_sub(index_set_count(set(this, INSERTIONS), 0, m.to))
            {
                return false;
            }
            index_set_remove(set(this, DELETIONS), m.from, 1);
            index_set_remove(set(this, INSERTIONS), m.to, 1);
            true
        });
    }
}

/// `void CollectionChangeBuilder::modify(size_t ndx, size_t col)`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder6modifyEmm"]
pub unsafe extern "C-unwind" fn ccb_modify(this: *mut u8, ndx: usize, col: usize) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        index_set_add(set(this, MODIFICATIONS), ndx);
        if !*flag(this, TRACK_COLUMNS) || col == NPOS {
            return;
        }
        index_set_add(column(this.add(COLUMNS), col as u64), ndx);
    }
}

/// The private `for_each_col(f)`: `modifications`, then every column in the
/// table's order.
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`.
unsafe fn for_each_col_own(this: *mut u8, mut f: impl FnMut(*mut IndexSet)) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        f(set(this, MODIFICATIONS));
        if *flag(this, TRACK_COLUMNS) {
            let mut n = ht::begin(this.add(COLUMNS));
            while !n.is_null() {
                f(n.add(0x10).cast());
                n = ht::next(n);
            }
        }
    }
}

/// `void CollectionChangeBuilder::insert(size_t index, size_t count, bool track_moves)`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder6insertEmmb"]
pub unsafe extern "C-unwind" fn ccb_insert(this: *mut u8, index: usize, count: usize, track_moves: u32) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let track_moves: bool = track_moves as u8 != 0;
        for_each_col_own(this, |col| index_set_shift_for_insert_at(col, index, count));
        if !track_moves {
            return;
        }
        index_set_insert_at(set(this, INSERTIONS), index, count);
        let m = &*moves(this);
        let mut p = m.b;
        while p != m.e {
            if (*p).to >= index {
                (*p).to = (*p).to.wrapping_add(count);
            }
            p = p.add(1);
        }
        *flag(this, WAS_CLEARED) = false;
    }
}

/// `void CollectionChangeBuilder::erase(size_t index)`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder5eraseEm"]
pub unsafe extern "C-unwind" fn ccb_erase(this: *mut u8, index: usize) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        for_each_col_own(this, |col| index_set_erase_at(col, index));
        let unshifted = index_set_erase_or_unshift(set(this, INSERTIONS), index);
        if unshifted != NPOS {
            index_set_add_shifted(set(this, DELETIONS), unshifted);
        }
        let m = &mut *moves(this);
        let mut i = 0usize;
        while i < m.len() {
            let p = m.b.add(i);
            if (*p).to == index {
                core::ptr::copy(p.add(1), p, m.len() - i - 1);
                m.e = m.e.sub(1);
                i = i.wrapping_sub(1);
            } else if (*p).to > index {
                (*p).to -= 1;
            }
            i = i.wrapping_add(1);
        }
    }
}

/// `void CollectionChangeBuilder::clear(size_t old_size)`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder5clearEm"]
pub unsafe extern "C-unwind" fn ccb_clear(this: *mut u8, mut old_size: usize) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        index_set_for_each_range(set(this, DELETIONS), |a, b| old_size = old_size.wrapping_add(b.wrapping_sub(a)));
        index_set_for_each_range(set(this, INSERTIONS), |a, b| old_size = old_size.wrapping_sub(b.wrapping_sub(a)));

        index_set_clear(set(this, MODIFICATIONS));
        index_set_clear(set(this, INSERTIONS));
        (*moves(this)).e = (*moves(this)).b;
        ht::clear::<ColumnsMap>(this.add(COLUMNS));
        index_set_set(set(this, DELETIONS), old_size);
        *flag(this, WAS_CLEARED) = true;
    }
}

/// `void CollectionChangeBuilder::move(size_t from, size_t to)`
///
/// # Safety
///
/// `this` points to a live `CollectionChangeBuilder`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder4moveEmm"]
pub unsafe extern "C-unwind" fn ccb_move(this: *mut u8, from: usize, to: usize) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        let mut updated_existing_move = false;
        {
            let m = &*moves(this);
            let mut p = m.b;
            while p != m.e {
                let mv = &mut *p;
                p = p.add(1);
                if mv.to != from {
                    // Shift other moves if this row is moving from one side of
                    // them to the other
                    if mv.to >= to && mv.to < from {
                        mv.to += 1;
                    } else if mv.to <= to && mv.to > from {
                        mv.to -= 1;
                    }
                    continue;
                }
                // Collapse A -> B, B -> C into a single A -> C move
                mv.to = to;
                updated_existing_move = true;
                index_set_erase_at(set(this, INSERTIONS), from);
                index_set_insert_at(set(this, INSERTIONS), to, 1);
            }
        }

        if !updated_existing_move {
            let mut shifted_from = index_set_erase_or_unshift(set(this, INSERTIONS), from);
            index_set_insert_at(set(this, INSERTIONS), to, 1);
            // Don't report deletions/moves for newly inserted rows
            if shifted_from != NPOS {
                shifted_from = index_set_add_shifted(set(this, DELETIONS), shifted_from);
                (*moves(this)).push(Move { from: shifted_from, to });
            }
        }

        for_each_col_own(this, |col| {
            let modified = index_set_contains(col, from);
            index_set_erase_at(col, from);
            if modified {
                index_set_insert_at(col, to, 1);
            } else {
                index_set_shift_for_insert_at(col, to, 1);
            }
        });
    }
}

/// `CollectionChangeSet CollectionChangeBuilder::finalize() &&`
///
/// # Safety
///
/// `ret` points to uninitialised change-set storage; `this` points to a live `CollectionChangeBuilder`, left moved-from.
#[export_name = "_ZNO5realm5_impl23CollectionChangeBuilder8finalizeEv"]
pub unsafe extern "C-unwind" fn ccb_finalize(ret: *mut u8, this: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        // Calculate which indices in the old collection were modified
        struct Local(IndexSet);
        impl Drop for Local {
            fn drop(&mut self) {
                // SAFETY: the guard owns the local IndexSet; it runs once.
                unsafe { index_set_destroy(&mut self.0) }
            }
        }
        let mut in_old = Local(IndexSet::null());
        index_set_copy_construct(&mut in_old.0, set(this, MODIFICATIONS));
        index_set_erase_at_set(&mut in_old.0, set(this, INSERTIONS));
        index_set_shift_for_insert_at_set(&mut in_old.0, set(this, DELETIONS));

        // No inserts in the final modification set
        index_set_remove_set(set(this, MODIFICATIONS), set(this, INSERTIONS));

        index_set_move_construct(set(ret, DELETIONS), set(this, DELETIONS));
        index_set_move_construct(set(ret, INSERTIONS), set(this, INSERTIONS));
        index_set_move_construct(set(ret, MODIFICATIONS), &mut in_old.0);
        index_set_move_construct(set(ret, MODIFICATIONS_NEW), set(this, MODIFICATIONS));
        moves(ret).write(core::mem::replace(&mut *moves(this), Moves::null()));
        *flag(ret, ROOT_WAS_DELETED) = *flag(this, ROOT_WAS_DELETED);
        *flag(ret, WAS_CLEARED) = *flag(this, WAS_CLEARED);
        ht::move_construct::<ColumnsMap>(ret.add(COLUMNS), this.add(COLUMNS));
        rb_reset(ret.add(PATHS));
        drop(in_old);
        ret
    }
}

// ---------------------------------------------------------------------------
// calculate()
// ---------------------------------------------------------------------------

/// The anonymous `RowInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
struct RowInfo {
    key: i64,
    prev_tv_index: usize,
    tv_index: usize,
}
const _: () = assert!(core::mem::size_of::<RowInfo>() == 24);

/// `LongestCommonSubsequenceCalculator::Row`
#[repr(C)]
#[derive(Clone, Copy)]
struct Row {
    key: i64,
    tv_index: usize,
}
const _: () = assert!(core::mem::size_of::<Row>() == 16);

/// `LongestCommonSubsequenceCalculator::Match`
#[repr(C)]
#[derive(Clone, Copy)]
struct Match {
    i: usize,
    j: usize,
    size: usize,
    modified: usize,
}
const _: () = assert!(core::mem::size_of::<Match>() == 32);

/// `find_longest_match`'s `Length`
#[repr(C)]
#[derive(Clone, Copy)]
struct Length {
    j: usize,
    len: usize,
}
const _: () = assert!(core::mem::size_of::<Length>() == 16);

/// A local `std::vector<T>`, freed when the scope ends or unwinds.
///
/// Invariant: the buffer is null, or `b..e` are initialised `T`s in an
/// `operator new` block that this vector owns. This module only grows it
/// with `reserve_empty`/`push` and only shrinks it by moving `e` back.
struct LocalVec<T>(RawVec<T>);
impl<T> LocalVec<T> {
    fn new() -> Self {
        LocalVec(RawVec::null())
    }
    /// `reserve(n)` on an empty vector.
    fn reserve_empty(&mut self, n: usize) {
        assert!(self.0.is_empty());
        // SAFETY: the vector is empty, so dropping its old buffer loses no
        // element; the new buffer keeps the invariant (b == e).
        unsafe { self.0.reserve_empty(n) }
    }
    /// `push_back(v)`.
    fn push(&mut self, v: T) {
        // SAFETY: by the invariant the buffer is valid; push writes `v` into
        // spare capacity or a grown buffer, keeping `b..e` initialised.
        unsafe { self.0.push(v) };
    }
    fn slice(&self) -> &[T] {
        if self.0.b.is_null() {
            &[]
        } else {
            // SAFETY: by the invariant, `b..e` are initialised and owned.
            unsafe { core::slice::from_raw_parts(self.0.b, self.0.len()) }
        }
    }
    fn slice_mut(&mut self) -> &mut [T] {
        if self.0.b.is_null() {
            &mut []
        } else {
            // SAFETY: by the invariant, `b..e` are initialised and owned;
            // `&mut self` makes the borrow unique.
            unsafe { core::slice::from_raw_parts_mut(self.0.b, self.0.len()) }
        }
    }
}
impl<T> Drop for LocalVec<T> {
    fn drop(&mut self) {
        // SAFETY: the vector owns its buffer (or it is null) and is not used again.
        unsafe { self.0.dealloc() }
    }
}

/// `std::sort` with the libstdc++ algorithm.
fn sort_by<T: Copy>(s: &mut [T], less: impl Fn(&T, &T) -> bool + Copy) {
    crate::std_sort::sort(s, less);
}

/// `build_row_info(rows)`: `reserve(size)`, one `RowInfo` per row, sorted
/// by key.
fn build_row_info(rows: &[i64]) -> LocalVec<RowInfo> {
    let mut info = LocalVec::new();
    info.reserve_empty(rows.len());
    for (i, &k) in rows.iter().enumerate() {
        info.push(RowInfo { key: k, prev_tv_index: NPOS, tv_index: i });
    }
    sort_by(info.slice_mut(), |l, r| l.key < r.key);
    info
}

struct Lcs<'a> {
    longest_matches: LocalVec<Match>,
    modified: *const IndexSet,
    a: &'a [Row],
    b: &'a [Row],
}

impl Lcs<'_> {
    /// # Safety
    ///
    /// `self.modified` points to a live `IndexSet`.
    unsafe fn find_longest_match(&self, begin1: usize, end1: usize, begin2: usize, end2: usize) -> Match {
        // SAFETY: the caller guarantees `modified`; the rest is slice and LocalVec work.
        unsafe {
            let mut prev: LocalVec<Length> = LocalVec::new();
            let mut cur: LocalVec<Length> = LocalVec::new();
            let mut best = Match { i: begin1, j: begin2, size: 0, modified: 0 };
            for i in begin1..end1 {
                // prev = std::move(cur), but keeping prev's buffer
                core::mem::swap(&mut cur.0, &mut prev.0);
                cur.0.e = cur.0.b;

                let ai = self.a[i].key;
                let b = self.b;
                // lower_bound by key
                let mut first = 0usize;
                let mut len = b.len();
                while len > 0 {
                    let half = len >> 1;
                    if b[first + half].key < ai {
                        first += half + 1;
                        len = len - half - 1;
                    } else {
                        len = half;
                    }
                }
                let mut it = first;
                while it != b.len() && b[it].key == ai {
                    let j = b[it].tv_index;
                    it += 1;
                    if j < begin2 {
                        continue;
                    }
                    if j >= end2 {
                        break;
                    }
                    let mut size = 1usize;
                    for pair in prev.slice().iter() {
                        if pair.j.wrapping_add(1) == j {
                            size = pair.len + 1;
                            break;
                        }
                    }
                    cur.push(Length { j, len: size });
                    if size > best.size {
                        best = Match { i: i + 1 - size, j: j + 1 - size, size, modified: NPOS };
                    } else if size == best.size {
                        if best.modified == NPOS {
                            best.modified = index_set_count(self.modified, best.j.wrapping_sub(size).wrapping_add(1), best.j.wrapping_add(1));
                        }
                        let count = index_set_count(self.modified, j.wrapping_sub(size).wrapping_add(1), j.wrapping_add(1));
                        if count < best.modified {
                            best = Match { i: i + 1 - size, j: j + 1 - size, size, modified: count };
                        }
                    }
                }
            }
            drop(cur);
            drop(prev);
            best
        }
    }

    /// # Safety
    ///
    /// `self.modified` points to a live `IndexSet`.
    unsafe fn find_longest_matches(&mut self, begin1: usize, end1: usize, begin2: usize, end2: usize) {
        // SAFETY: the caller guarantees `modified`.
        unsafe {
            let m = self.find_longest_match(begin1, end1, begin2, end2);
            if m.size == 0 {
                return;
            }
            if m.i > begin1 && m.j > begin2 {
                self.find_longest_matches(begin1, m.i, begin2, m.j);
            }
            self.longest_matches.push(m);
            // Upstream compares m.i against end2 here, not end1: mirrored.
            if m.i + m.size < end2 && m.j + m.size < end2 {
                self.find_longest_matches(m.i + m.size, end1, m.j + m.size, end2);
            }
        }
    }
}

/// The anonymous `calculate_moves_sorted(rows, changeset)`.
///
/// # Safety
///
/// `changeset` points to a live `CollectionChangeBuilder`.
unsafe fn calculate_moves_sorted(rows: &[RowInfo], changeset: *mut u8) {
    // SAFETY: the caller guarantees a live builder.
    unsafe {
        let mut a: LocalVec<Row> = LocalVec::new();
        let mut b: LocalVec<Row> = LocalVec::new();
        a.reserve_empty(rows.len());
        for row in rows {
            a.push(Row { key: row.key, tv_index: row.prev_tv_index });
        }
        sort_by(a.slice_mut(), |l, r| (l.tv_index, l.key) < (r.tv_index, r.key));

        let av = a.slice();
        let mut first_difference = NPOS;
        for i in 0..av.len() {
            if av[i].key != rows[i].key {
                first_difference = i;
                break;
            }
        }
        if first_difference == NPOS {
            drop(b);
            drop(a);
            return;
        }

        b.reserve_empty(rows.len());
        for (i, row) in rows.iter().enumerate() {
            b.push(Row { key: row.key, tv_index: i });
        }
        sort_by(b.slice_mut(), |l, r| (l.key, l.tv_index) < (r.key, r.tv_index));

        let matches = {
            let mut lcs = Lcs { longest_matches: LocalVec::new(), modified: set(changeset, MODIFICATIONS), a: a.slice(), b: b.slice() };
            let (na, nb) = (lcs.a.len(), lcs.b.len());
            lcs.find_longest_matches(first_difference, na, first_difference, nb);
            lcs.longest_matches.push(Match { i: na, j: nb, size: 0, modified: 0 });
            // `auto matches = LCS(...).m_longest_matches`: moved out.
            core::mem::replace(&mut lcs.longest_matches, LocalVec::new())
        };

        let av = a.slice();
        let (mut i, mut j) = (first_difference, first_difference);
        for m in matches.slice().iter().copied() {
            while i < m.i {
                index_set_add(set(changeset, DELETIONS), av[i].tv_index);
                i += 1;
            }
            while j < m.j {
                index_set_add(set(changeset, INSERTIONS), rows[j].tv_index);
                j += 1;
            }
            i = i.wrapping_add(m.size);
            j = j.wrapping_add(m.size);
        }
        drop(matches);
        drop(b);
        drop(a);
    }
}

/// A `FunctionRef<bool(T)>` for a `T` passed as one integer register.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FnRef {
    obj: *mut u8,
    cb: unsafe extern "C-unwind" fn(*mut u8, u64) -> bool,
}
const _: () = assert!(core::mem::size_of::<FnRef>() == 16);

/// The anonymous `calculate(ret, old_rows, new_rows, key_did_change, in_table_order)`.
///
/// # Safety
///
/// `ret` points to a live `CollectionChangeBuilder`; `did_change` is a valid
/// `FunctionRef` for the call.
unsafe fn calculate(ret: *mut u8, old_rows: &mut LocalVec<RowInfo>, new_rows: &mut LocalVec<RowInfo>, did_change: FnRef, in_table_order: bool) {
    // SAFETY: the caller guarantees the builder and the callback.
    unsafe {
        {
            let old = old_rows.slice();
            let new = new_rows.slice_mut();
            let (mut i, mut j) = (0usize, 0usize);
            while i < old.len() && j < new.len() {
                let old_index = old[i];
                let new_index = &mut new[j];
                if old_index.key == new_index.key {
                    new_index.prev_tv_index = old[i].tv_index;
                    i += 1;
                    j += 1;
                } else if old_index.key < new_index.key {
                    index_set_add(set(ret, DELETIONS), old_index.tv_index);
                    i += 1;
                } else {
                    index_set_add(set(ret, INSERTIONS), new_index.tv_index);
                    j += 1;
                }
            }
            while i < old.len() {
                index_set_add(set(ret, DELETIONS), old[i].tv_index);
                i += 1;
            }
            while j < new.len() {
                index_set_add(set(ret, INSERTIONS), new[j].tv_index);
                j += 1;
            }
        }

        // Filter out the new insertions (std::remove_if + erase)
        {
            let v = &mut new_rows.0;
            let e = v.e;
            let mut first = v.b;
            while first != e && (*first).prev_tv_index != NPOS {
                first = first.add(1);
            }
            if first != e {
                let mut result = first;
                first = first.add(1);
                while first != e {
                    if (*first).prev_tv_index != NPOS {
                        *result = *first;
                        result = result.add(1);
                    }
                    first = first.add(1);
                }
                v.e = result;
            }
        }
        sort_by(new_rows.slice_mut(), |l, r| l.tv_index < r.tv_index);

        for row in new_rows.slice().iter() {
            if (did_change.cb)(did_change.obj, row.key as u64) {
                index_set_add(set(ret, MODIFICATIONS), row.tv_index);
            }
        }

        if !in_table_order {
            calculate_moves_sorted(new_rows.slice(), ret);
        }
    }
}

/// The shared body of both `calculate` overloads: `ret` default-built, the
/// new rows' info built before the old rows', freed in the reverse order.
///
/// # Safety
///
/// `ret` points to uninitialised builder storage; `did_change` is a valid
/// `FunctionRef` for the call.
unsafe fn calculate_into(ret: *mut u8, prev: &[i64], next: &[i64], did_change: FnRef, in_table_order: bool) -> *mut u8 {
    // SAFETY: the caller guarantees the storage and the callback.
    unsafe {
        builder_default(ret);
        struct Ret(*mut u8);
        impl Drop for Ret {
            fn drop(&mut self) {
                // SAFETY: the guard holds the constructed result; it runs only on unwind (forgotten otherwise).
                unsafe { ccs_destroy(self.0) }
            }
        }
        let guard = Ret(ret);
        let mut new_rows = build_row_info(next);
        let mut old_rows = build_row_info(prev);
        calculate(ret, &mut old_rows, &mut new_rows, did_change, in_table_order);
        drop(old_rows);
        drop(new_rows);
        core::mem::forget(guard);
        ret
    }
}

/// # Safety
///
/// `v` points to a live `std::vector` of 8-byte integers that outlives `'a`.
#[inline]
unsafe fn vec_i64<'a>(v: *const u8) -> &'a [i64] {
    // SAFETY: the caller guarantees a live vector; `b..e` are initialised.
    unsafe {
        let b = *(v as *const *const i64);
        let e = *(v.add(8) as *const *const i64);
        if b.is_null() {
            &[]
        } else {
            core::slice::from_raw_parts(b, e.offset_from(b) as usize)
        }
    }
}

/// `static CollectionChangeBuilder calculate(const ObjKeys&, const ObjKeys&,
/// util::FunctionRef<bool(ObjKey)>, bool in_table_order)`
///
/// # Safety
///
/// `ret` points to uninitialised builder storage; `prev` and `next` point to
/// live `ObjKeys`; `obj`/`cb` form a valid `FunctionRef<bool(ObjKey)>`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder9calculateERKNS_7ObjKeysES4_NS_4util11FunctionRefIFbNS_6ObjKeyEEEEb"]
pub unsafe extern "C-unwind" fn ccb_calculate_keys(
    ret: *mut u8,
    prev: *const u8,
    next: *const u8,
    obj: *mut u8,
    cb: unsafe extern "C-unwind" fn(*mut u8, u64) -> bool,
    in_table_order: bool,
) -> *mut u8 {
    // SAFETY: the caller guarantees all pointers.
    unsafe {
        calculate_into(ret, vec_i64(prev), vec_i64(next), FnRef { obj, cb }, in_table_order)
    }
}

/// `static CollectionChangeBuilder calculate(std::vector<size_t> const&,
/// std::vector<size_t> const&, util::FunctionRef<bool(size_t)>)`
///
/// # Safety
///
/// `ret` points to uninitialised builder storage; `prev` and `next` point to
/// live `std::vector<size_t>`s; `obj`/`cb` form a valid `FunctionRef<bool(size_t)>`.
#[export_name = "_ZN5realm5_impl23CollectionChangeBuilder9calculateERKSt6vectorImSaImEES6_NS_4util11FunctionRefIFbmEEE"]
pub unsafe extern "C-unwind" fn ccb_calculate_rows(
    ret: *mut u8,
    prev: *const u8,
    next: *const u8,
    obj: *mut u8,
    cb: unsafe extern "C-unwind" fn(*mut u8, u64) -> bool,
) -> *mut u8 {
    // SAFETY: the caller guarantees all pointers.
    unsafe {
        calculate_into(ret, vec_i64(prev), vec_i64(next), FnRef { obj, cb }, false)
    }
}

const _: () = assert!(CCS_SIZE == TRACK_COLUMNS);
