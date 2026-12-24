//! Port of `realm/set.cpp`: the out-of-line members of `Set<T>` / `SetBase` /
//! `LnkSet`.
//!
//! Format-relevant paths (reached by traces and by file upgrades):
//! - `Set<ObjKey|ObjLink|Mixed>::do_insert/do_erase/do_clear` add or remove
//!   the backlink first, then insert/erase in the B+-tree through
//!   `bptree_insert` with the header's own insert lambda (the inline
//!   `BPlusTree<T>::insert`) or the virtual `BPlusTreeBase::erase`.
//! - `Set<Mixed>::migrate` and the `migration_resort` family run while a file
//!   is upgraded. `resort_range` sorts an index vector with libstdc++'s
//!   introsort and then applies the permutation with B+-tree swaps, so the
//!   swap sequence (and therefore the file) depends on libstdc++'s exact
//!   algorithm; `cxx_sort` mirrors it step for step.
//!
//! The set algebra (`assign_union` etc.) mirrors the `<algorithm>` calls and
//! the `std::vector<Mixed>` growth (`size + max(size, 1)`) so the heap history
//! matches the C++.

use crate::abi::layout as L;
use crate::cxx::{operator_new, PendingException};
use crate::to_string::{ostream_insert, Ostream};
use core::mem::MaybeUninit;

const _: () = assert!(L::SetObjKey_IMPL_BASE == 0 && L::SetObjKey_SETBASE_BASE == 0);
const _: () = assert!(L::SetObjKey_COLLECTION_BASE == 0);
const _: () = assert!(L::Mixed_SIZE == 24 && L::Mixed_m_type == 0 && L::Mixed_link_val == 8);
const _: () = assert!(L::ObjLink_m_obj_key == 0 && L::ObjLink_m_table_key == 8);
const _: () = assert!(L::CascadeState_SIZE == 64 && L::CascadeState_m_mode == 0);
const _: () = assert!(L::CascadeState_m_to_be_deleted == 8 && L::CascadeState_m_to_be_nullified == 32);
const _: () = assert!(L::CascadeState_m_group == 56);
const _: () = assert!(L::TableRef_SIZE == 16);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mixed {
    m_type: u32,
    _pad: u32,
    w: [u64; 2],
}

impl Mixed {
    const NULL: Mixed = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
    /// `Mixed::is_type(t)` for the stored `type + 1`.
    pub(crate) fn is(&self, t: i32) -> bool {
        self.m_type == (t + 1) as u32
    }
    fn link(&self) -> ObjLink {
        ObjLink { key: self.w[0] as i64, table: self.w[1] as u32, _pad: 0 }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjLink {
    key: i64,
    table: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TableRef {
    ptr: *mut u8,
    ver: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InsertResult {
    ndx: usize,
    flag: usize,
}

/// `util::FunctionRef<Sig>`: a callable's address and its trampoline.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FunctionRef {
    pub(crate) obj: *mut u8,
    pub(crate) call: *const u8,
}

type InsertFun = unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> usize;

#[allow(clashing_extern_declarations)] // Mixed::to_json is also bound by dictionary/json.rs
extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZTIN5realm14CollectionBaseE"]
    static TI_COLLECTION_BASE: u8;
    #[link_name = "_ZTIN5realm7SetBaseE"]
    static TI_SET_BASE: u8;
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
    #[link_name = "_ZNK5realm5Mixed7compareERKS0_"]
    fn mixed_compare(this: *const Mixed, other: *const Mixed) -> i32;
    #[link_name = "_ZNK5realm5Mixed7to_jsonERSoNS_14JSONOutputModeE"]
    pub(crate) fn mixed_to_json(this: *const Mixed, out: *mut Ostream, mode: i32);
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm13BPlusTreeBase13bptree_insertEmNS_4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEE"]
    fn bptree_insert(tree: *mut u8, n: usize, f: FunctionRef);
    #[link_name = "_ZN5realm13BPlusTreeNode16set_context_flagEb"]
    fn set_context_flag(node: *mut u8, b: bool);
    #[link_name = "_ZNK5realm14CollectionBase13out_of_boundsEPKcmm"]
    fn out_of_bounds(this: *const u8, msg: *const u8, index: usize, size: usize);
    #[link_name = "_ZNK5realm3Obj12set_backlinkENS_6ColKeyENS_7ObjLinkE"]
    fn obj_set_backlink(obj: *const u8, col: u64, link: ObjLink);
    #[link_name = "_ZNK5realm3Obj15remove_backlinkENS_6ColKeyENS_7ObjLinkERNS_12CascadeStateE"]
    fn obj_remove_backlink(obj: *const u8, col: u64, link: ObjLink, state: *mut u8) -> bool;
    #[link_name = "_ZNK5realm3Obj16get_target_tableENS_6ColKeyE"]
    fn obj_get_target_table(obj: *const u8, col: u64) -> TableRef;
    #[link_name = "_ZNK5realm5Table22get_opposite_table_keyENS_6ColKeyE"]
    fn table_get_opposite_table_key(table: *const u8, col: u64) -> u32;
    #[link_name = "_ZN5realm5Table16remove_recursiveERNS_12CascadeStateE"]
    fn table_remove_recursive(table: *mut u8, state: *mut u8);
    #[link_name = "_ZNK5realm5Table16get_parent_groupEv"]
    fn table_get_parent_group(table: *const u8) -> *mut u8;
    #[link_name = "_ZN5realm5Table13remove_objectENS_6ObjKeyE"]
    fn table_remove_object(table: *mut u8, key: i64);
    #[link_name = "_ZN5realm5Table16batch_erase_rowsERKNS_9BPlusTreeINS_6ObjKeyEEE"]
    fn table_batch_erase_rows(table: *mut u8, tree: *const u8);
    #[link_name = "_ZNK5realm8TableRefptEv"]
    fn table_ref_arrow(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm8TableRefdeEv"]
    fn table_ref_deref(r: *const TableRef) -> *mut u8;
    #[link_name = "_ZNK5realm5Group8validateENS_7ObjLinkE"]
    fn group_validate(group: *const u8, link: ObjLink);
    #[link_name = "_ZN5realm5_impl25check_for_last_unresolvedEPNS_9BPlusTreeINS_6ObjKeyEEE"]
    fn check_for_last_unresolved(tree: *mut u8);

    #[link_name = "_ZNK5realm3SetINS_6ObjKeyEE16update_if_neededEv"]
    fn set_objkey_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZNK5realm3SetINS_7ObjLinkEE16update_if_neededEv"]
    fn set_objlink_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZNK5realm3SetINS_5MixedEE16update_if_neededEv"]
    pub(crate) fn set_mixed_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZNK5realm3SetINS_10StringDataEE16update_if_neededEv"]
    fn set_string_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZNK5realm3SetINS_10BinaryDataEE16update_if_neededEv"]
    fn set_binary_update_if_needed(this: *const u8) -> i32;
    #[link_name = "_ZNK5realm3SetINS_6ObjKeyEE3getEm"]
    fn set_objkey_get(this: *const u8, ndx: usize) -> i64;
    #[link_name = "_ZNK5realm6LnkSet7get_keyEm"]
    fn lnkset_get_key(this: *const u8, ndx: usize) -> i64;

    #[link_name = "_ZNK5realm10ArrayMixed3getEm"]
    fn array_mixed_get(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed;
    #[link_name = "_ZNK5realm9BPlusTreeINS_5MixedEE12get_uncachedEm"]
    fn bptree_mixed_get_uncached(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed;
    #[link_name = "_ZNK5realm14ArrayTypedLink3getEm"]
    fn array_typed_link_get(this: *const u8, ndx: usize) -> ObjLink;
    #[link_name = "_ZNK5realm9BPlusTreeINS_7ObjLinkEE12get_uncachedEm"]
    fn bptree_objlink_get_uncached(this: *const u8, ndx: usize) -> ObjLink;

    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_6ObjKeyEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn insert_fun_objkey(obj: *mut u8, node: *mut u8, ndx: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_7ObjLinkEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn insert_fun_objlink(obj: *mut u8, node: *mut u8, ndx: usize) -> usize;
    #[link_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_5MixedEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
    fn insert_fun_mixed(obj: *mut u8, node: *mut u8, ndx: usize) -> usize;

    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

// ---------------------------------------------------------------------------
// Raw access helpers

#[inline(always)]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    (p.add(off) as *const T).read_unaligned()
}
#[inline(always)]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    (p.add(off) as *mut T).write_unaligned(v)
}
/// The function at byte offset `slot` of `obj`'s vtable.
#[inline(always)]
unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    let vt: *const u8 = rd(obj, 0);
    rd(vt, slot)
}

pub(crate) unsafe fn m_tree(this: *const u8) -> *mut u8 {
    rd(this, L::SetBase_m_tree)
}
pub(crate) unsafe fn tree_size(tree: *const u8) -> usize {
    rd(tree, L::BPlusTreeBase_m_size)
}
unsafe fn tree_add_size(tree: *mut u8, d: isize) {
    let s: usize = rd(tree, L::BPlusTreeBase_m_size);
    wr(tree, L::BPlusTreeBase_m_size, s.wrapping_add(d as usize));
}
unsafe fn col_key(this: *const u8) -> u64 {
    rd(this, L::SetImpl_m_col_key)
}

/// `CollectionBaseImpl::check_parent()` + `m_parent`.
unsafe fn parent(this: *const u8) -> *mut u8 {
    let p: *mut u8 = rd(this, L::SetImpl_m_parent);
    if p.is_null() {
        throw_stale_accessor(b"Collection has no owner");
    }
    p
}

#[cold]
unsafe fn throw_stale_accessor(msg: &[u8]) -> ! {
    use crate::exceptions::StaleAccessor;
    let pe = PendingException::new(L::Exception_SIZE);
    let e = pe.ptr();
    crate::exceptions::logic_error_c1(e, crate::error_codes::code::StaleAccessor, msg.len(), msg.as_ptr());
    *(e as *mut *const u8) = (StaleAccessor::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    pe.throw(StaleAccessor::TI.as_ptr().cast(), stale_accessor_d1)
}
unsafe extern "C" fn stale_accessor_d1(this: *mut u8) {
    crate::exceptions::StaleAccessor::d1(this)
}

/// `get_table_unchecked()`: `m_parent->get_table().unchecked_ptr()`.
unsafe fn table_unchecked(this: *const u8) -> *mut u8 {
    let p = parent(this);
    let f: unsafe extern "C-unwind" fn(*const u8) -> TableRef =
        core::mem::transmute(vfn(p, L::CollectionParent_get_table_VSLOT));
    f(p).ptr
}

/// `get_obj()`: `m_parent->get_object()`.
unsafe fn parent_obj(this: *const u8) -> *const u8 {
    let p = parent(this);
    let f: unsafe extern "C-unwind" fn(*const u8) -> *const u8 =
        core::mem::transmute(vfn(p, L::CollectionParent_get_object_VSLOT));
    f(p)
}

/// `BPlusTreeBase::erase(n)` (virtual; the C++ devirtualises it speculatively
/// into the same `bptree_erase` + `m_size--`).
unsafe fn tree_erase(tree: *mut u8, n: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, usize) = core::mem::transmute(vfn(tree, L::BPlusTreeBase_erase_VSLOT));
    f(tree, n)
}

/// `BPlusTreeBase::swap(a, b)` (virtual).
unsafe fn tree_swap(tree: *mut u8, a: usize, b: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) =
        core::mem::transmute(vfn(tree, L::BPlusTreeBase_swap_VSLOT));
    f(tree, a, b)
}

/// The inline `BPlusTree<T>::insert(n, value)`: `bptree_insert` with the
/// header's lambda (which holds a copy of `value`), then `m_size++`.
unsafe fn tree_insert<T: Copy>(tree: *mut u8, n: usize, value: T, fun: InsertFun) {
    let mut lambda = value;
    bptree_insert(tree, n, FunctionRef { obj: (&raw mut lambda).cast(), call: fun as *const u8 });
    tree_add_size(tree, 1);
}

/// `BPlusTree<T>::get(n)`: the cached leaf if `n` is inside it, otherwise
/// `get_uncached` (which re-caches).
unsafe fn mixed_tree_get(tree: *const u8, n: usize) -> Mixed {
    let begin: usize = rd(tree, L::BPlusTreeBase_m_cached_leaf_begin);
    let mut out = MaybeUninit::<Mixed>::uninit();
    if n >= begin && n < rd::<usize>(tree, L::BPlusTreeBase_m_cached_leaf_end) {
        let leaf = tree.add(L::BPlusTreeMixed_m_leaf_cache + L::BPlusTreeMixed_LeafNode_ARRAY_BASE);
        array_mixed_get(out.as_mut_ptr(), leaf, n - begin);
    } else {
        bptree_mixed_get_uncached(out.as_mut_ptr(), tree, n);
    }
    out.assume_init()
}

unsafe fn objlink_tree_get(tree: *const u8, n: usize) -> ObjLink {
    let begin: usize = rd(tree, L::BPlusTreeBase_m_cached_leaf_begin);
    if n >= begin && n < rd::<usize>(tree, L::BPlusTreeBase_m_cached_leaf_end) {
        let leaf = tree.add(L::BPlusTreeObjLink_m_leaf_cache + L::BPlusTreeObjLink_LeafNode_ARRAY_BASE);
        array_typed_link_get(leaf, n - begin)
    } else {
        bptree_objlink_get_uncached(tree, n)
    }
}

const GET_MSG: &[u8] = b"get()\0";

/// The inline `Set<T>::get(ndx)`: `size()` (through `update_if_needed`), the
/// bounds check, then the tree read.
unsafe fn checked_index(this: *const u8, ndx: usize, update: unsafe extern "C-unwind" fn(*const u8) -> i32) {
    let sz = if update(this) != L::UpdateStatus_Detached { tree_size(m_tree(this)) } else { 0 };
    if ndx >= sz {
        out_of_bounds(this, GET_MSG.as_ptr(), ndx, sz);
    }
}

pub(crate) unsafe fn set_mixed_get(this: *const u8, ndx: usize) -> Mixed {
    checked_index(this, ndx, set_mixed_update_if_needed);
    mixed_tree_get(m_tree(this), ndx)
}

unsafe fn set_objlink_get(this: *const u8, ndx: usize) -> ObjLink {
    checked_index(this, ndx, set_objlink_update_if_needed);
    objlink_tree_get(m_tree(this), ndx)
}

/// `Set<T>::size()`: `update() ? m_tree->size() : 0`.
unsafe fn set_size(this: *const u8, update: unsafe extern "C-unwind" fn(*const u8) -> i32) -> usize {
    if update(this) != L::UpdateStatus_Detached {
        tree_size(m_tree(this))
    } else {
        0
    }
}

/// A `CascadeState` on the stack; its two vectors are freed in reverse member
/// order when it goes out of scope (also while an exception unwinds).
struct Cascade {
    buf: [u64; 8],
}

impl Cascade {
    fn new(old_key: i64) -> Self {
        let mut c = Cascade { buf: [0; 8] };
        // is_unresolved() (key <= -2) selects Mode::All, otherwise Mode::Strong.
        let mode = if old_key < -1 { L::CascadeState_Mode_All } else { L::CascadeState_Mode_Strong };
        c.buf[0] = mode as u32 as u64;
        c
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}

impl Drop for Cascade {
    fn drop(&mut self) {
        unsafe {
            for off in [L::CascadeState_m_to_be_nullified, L::CascadeState_m_to_be_deleted] {
                let p = self.ptr();
                let start: *mut u8 = rd(p, off);
                if !start.is_null() {
                    let eos: usize = rd(p, off + 16);
                    operator_delete(start, eos - start as usize);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// SetBase replication hooks

/// `void SetBase::insert_repl(Replication*, size_t, Mixed) const`
#[export_name = "_ZNK5realm7SetBase11insert_replEPNS_11ReplicationEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn insert_repl(this: *const u8, repl: *mut u8, index: usize, value: Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed) =
        core::mem::transmute(vfn(repl, L::Replication_set_insert_VSLOT));
    f(repl, this, index, value)
}

/// `void SetBase::erase_repl(Replication*, size_t, Mixed) const`
#[export_name = "_ZNK5realm7SetBase10erase_replEPNS_11ReplicationEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn erase_repl(this: *const u8, repl: *mut u8, index: usize, value: Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, Mixed) =
        core::mem::transmute(vfn(repl, L::Replication_set_erase_VSLOT));
    f(repl, this, index, value)
}

/// `void SetBase::clear_repl(Replication*) const`
#[export_name = "_ZNK5realm7SetBase10clear_replEPNS_11ReplicationE"]
pub unsafe extern "C-unwind" fn clear_repl(this: *const u8, repl: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) =
        core::mem::transmute(vfn(repl, L::Replication_set_clear_VSLOT));
    f(repl, this)
}

// ---------------------------------------------------------------------------
// Set<ObjKey>

/// `void Set<ObjKey>::do_insert(size_t, ObjKey)`
#[export_name = "_ZN5realm3SetINS_6ObjKeyEE9do_insertEmS1_"]
pub unsafe extern "C-unwind" fn objkey_do_insert(this: *mut u8, ndx: usize, target_key: i64) {
    let origin_table = table_unchecked(this);
    let col = col_key(this);
    let target_table_key = table_get_opposite_table_key(origin_table, col);
    obj_set_backlink(parent_obj(this), col, ObjLink { key: target_key, table: target_table_key, _pad: 0 });
    let tree = m_tree(this);
    tree_insert(tree, ndx, target_key, insert_fun_objkey);
    if target_key < -1 {
        set_context_flag(rd(tree, L::BPlusTreeBase_m_root), true);
    }
}

/// `void Set<ObjKey>::do_erase(size_t)`
#[export_name = "_ZN5realm3SetINS_6ObjKeyEE8do_eraseEm"]
pub unsafe extern "C-unwind" fn objkey_do_erase(this: *mut u8, ndx: usize) {
    let origin_table = table_unchecked(this);
    let col = col_key(this);
    let target_table_key = table_get_opposite_table_key(origin_table, col);
    let old_key = set_objkey_get(this, ndx);
    let mut state = Cascade::new(old_key);
    let link = ObjLink { key: old_key, table: target_table_key, _pad: 0 };
    let recurse = obj_remove_backlink(parent_obj(this), col, link, state.ptr());
    tree_erase(m_tree(this), ndx);
    if recurse {
        table_remove_recursive(origin_table, state.ptr());
    }
    if old_key < -1 {
        check_for_last_unresolved(m_tree(this));
    }
}

/// `void Set<ObjKey>::do_clear()`
#[export_name = "_ZN5realm3SetINS_6ObjKeyEE8do_clearEv"]
pub unsafe extern "C-unwind" fn objkey_do_clear(this: *mut u8) {
    let mut ndx = set_size(this, set_objkey_update_if_needed);
    while ndx > 0 {
        ndx -= 1;
        objkey_do_erase(this, ndx);
    }
    set_context_flag(rd(m_tree(this), L::BPlusTreeBase_m_root), false);
}

/// `void Set<ObjKey>::migrate()` (empty)
#[export_name = "_ZN5realm3SetINS_6ObjKeyEE7migrateEv"]
pub unsafe extern "C" fn objkey_migrate(_this: *mut u8) {}

// ---------------------------------------------------------------------------
// Set<ObjLink>

/// `void Set<ObjLink>::do_insert(size_t, ObjLink)`
#[export_name = "_ZN5realm3SetINS_7ObjLinkEE9do_insertEmS1_"]
pub unsafe extern "C-unwind" fn objlink_do_insert(this: *mut u8, ndx: usize, target_link: ObjLink) {
    obj_set_backlink(parent_obj(this), col_key(this), target_link);
    tree_insert(m_tree(this), ndx, target_link, insert_fun_objlink);
}

/// `void Set<ObjLink>::do_erase(size_t)`
#[export_name = "_ZN5realm3SetINS_7ObjLinkEE8do_eraseEm"]
pub unsafe extern "C-unwind" fn objlink_do_erase(this: *mut u8, ndx: usize) {
    let old_link = set_objlink_get(this, ndx);
    let mut state = Cascade::new(old_link.key);
    let recurse = obj_remove_backlink(parent_obj(this), col_key(this), old_link, state.ptr());
    tree_erase(m_tree(this), ndx);
    if recurse {
        table_remove_recursive(table_unchecked(this), state.ptr());
    }
}

// ---------------------------------------------------------------------------
// Set<Mixed>

/// `void Set<Mixed>::do_insert(size_t, Mixed)`
#[export_name = "_ZN5realm3SetINS_5MixedEE9do_insertEmS1_"]
pub unsafe extern "C-unwind" fn mixed_do_insert(this: *mut u8, ndx: usize, value: Mixed) {
    if value.is(L::DataType_TypedLink) {
        let target_link = value.link();
        group_validate(table_get_parent_group(table_unchecked(this)), target_link);
        obj_set_backlink(parent_obj(this), col_key(this), target_link);
    }
    tree_insert(m_tree(this), ndx, value, insert_fun_mixed);
}

/// `void Set<Mixed>::do_erase(size_t)`
#[export_name = "_ZN5realm3SetINS_5MixedEE8do_eraseEm"]
pub unsafe extern "C-unwind" fn mixed_do_erase(this: *mut u8, ndx: usize) {
    let old_value = set_mixed_get(this, ndx);
    if old_value.is(L::DataType_TypedLink) {
        let old_link = old_value.link();
        let mut state = Cascade::new(old_link.key);
        let recurse = obj_remove_backlink(parent_obj(this), col_key(this), old_link, state.ptr());
        tree_erase(m_tree(this), ndx);
        if recurse {
            table_remove_recursive(table_unchecked(this), state.ptr());
        }
    } else {
        tree_erase(m_tree(this), ndx);
    }
}

/// `void Set<Mixed>::do_clear()`
#[export_name = "_ZN5realm3SetINS_5MixedEE8do_clearEv"]
pub unsafe extern "C-unwind" fn mixed_do_clear(this: *mut u8) {
    let mut ndx = set_size(this, set_mixed_update_if_needed);
    while ndx > 0 {
        ndx -= 1;
        mixed_do_erase(this, ndx);
    }
}

/// `void Set<Mixed>::migrate()`: move every string in front of the binaries.
#[export_name = "_ZN5realm3SetINS_5MixedEE7migrateEv"]
pub unsafe extern "C-unwind" fn mixed_migrate(this: *mut u8) {
    let size = |this: *mut u8| set_size(this, set_mixed_update_if_needed);
    let mut first_binary = size(this);
    let my_tree = m_tree(this);
    let mut n = 0;
    while n < size(this) {
        if mixed_tree_get(my_tree, n).is(L::DataType_Binary) {
            first_binary = n;
            break;
        }
        n += 1;
    }
    let mut n = first_binary;
    while n < size(this) {
        if mixed_tree_get(my_tree, n).is(L::DataType_String) {
            tree_insert(my_tree, first_binary, Mixed::NULL, insert_fun_mixed);
            tree_swap(my_tree, n + 1, first_binary);
            tree_erase(my_tree, n + 1);
            first_binary += 1;
        }
        n += 1;
    }
}

/// `void Set<Mixed>::migration_resort()`: resort the strings and binaries.
#[export_name = "_ZN5realm3SetINS_5MixedEE16migration_resortEv"]
pub unsafe extern "C-unwind" fn mixed_migration_resort(this: *mut u8) {
    // std::lower_bound(begin(), end(), StringData(""))
    let empty = Mixed { m_type: (L::DataType_String + 1) as u32, _pad: 0, w: [b"\0".as_ptr() as u64, 0] };
    let mut first = 0usize;
    let mut len = set_size(this, set_mixed_update_if_needed) as isize;
    while len > 0 {
        let half = len >> 1;
        let mid = first + half as usize;
        let v = set_mixed_get(this, mid);
        if mixed_compare(&v, &empty) < 0 {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    // std::partition_point(first_string, end(), is String or Binary)
    let first_string = first;
    let mut len = set_size(this, set_mixed_update_if_needed) as isize - first as isize;
    while len > 0 {
        let half = len >> 1;
        let mid = first + half as usize;
        let v = set_mixed_get(this, mid);
        if v.is(L::DataType_String) || v.is(L::DataType_Binary) {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    resort_range(this, first_string, first);
}

/// `void Set<StringData>::migration_resort()`
#[export_name = "_ZN5realm3SetINS_10StringDataEE16migration_resortEv"]
pub unsafe extern "C-unwind" fn string_migration_resort(this: *mut u8) {
    let sz = set_size(this, set_string_update_if_needed);
    resort_range(this, 0, sz);
}

/// `void Set<BinaryData>::migration_resort()`
#[export_name = "_ZN5realm3SetINS_10BinaryDataEE16migration_resortEv"]
pub unsafe extern "C-unwind" fn binary_migration_resort(this: *mut u8) {
    let sz = set_size(this, set_binary_update_if_needed);
    resort_range(this, 0, sz);
}

// ---------------------------------------------------------------------------
// Virtual CollectionBase / SetBase calls

pub(crate) unsafe fn v_size(c: *const u8) -> usize {
    let f: unsafe extern "C-unwind" fn(*const u8) -> usize = core::mem::transmute(vfn(c, L::CollectionBase_size_VSLOT));
    f(c)
}
pub(crate) unsafe fn v_get_any(c: *const u8, ndx: usize) -> Mixed {
    let f: unsafe extern "C-unwind" fn(*mut Mixed, *const u8, usize) -> *mut Mixed =
        core::mem::transmute(vfn(c, L::CollectionBase_get_any_VSLOT));
    let mut out = MaybeUninit::<Mixed>::uninit();
    f(out.as_mut_ptr(), c, ndx);
    out.assume_init()
}
unsafe fn v_clear(c: *mut u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(c, L::CollectionBase_clear_VSLOT));
    f(c)
}
unsafe fn v_insert_any(c: *mut u8, v: Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, Mixed) -> InsertResult =
        core::mem::transmute(vfn(c, L::SetBase_insert_any_VSLOT));
    f(c, v);
}
unsafe fn v_erase_any(c: *mut u8, v: Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, Mixed) -> InsertResult =
        core::mem::transmute(vfn(c, L::SetBase_erase_any_VSLOT));
    f(c, v);
}

fn less(a: &Mixed, b: &Mixed) -> bool {
    unsafe { mixed_compare(a, b) < 0 }
}

// ---------------------------------------------------------------------------
// libstdc++ std::sort (introsort + final insertion sort), element by element.

const S_THRESHOLD: isize = 16;

pub(crate) unsafe fn cxx_sort<T: Copy, F: FnMut(&T, &T) -> bool>(first: *mut T, last: *mut T, comp: &mut F) {
    if first == last {
        return;
    }
    let n = last.offset_from(first);
    let lg = (usize::BITS - 1 - (n as usize).leading_zeros()) as isize;
    introsort_loop(first, last, lg * 2, comp);
    final_insertion_sort(first, last, comp);
}

unsafe fn introsort_loop<T: Copy, F: FnMut(&T, &T) -> bool>(
    first: *mut T,
    mut last: *mut T,
    mut depth_limit: isize,
    comp: &mut F,
) {
    while last.offset_from(first) > S_THRESHOLD {
        if depth_limit == 0 {
            partial_sort(first, last, last, comp);
            return;
        }
        depth_limit -= 1;
        let cut = unguarded_partition_pivot(first, last, comp);
        introsort_loop(cut, last, depth_limit, comp);
        last = cut;
    }
}

unsafe fn iter_swap<T: Copy>(a: *mut T, b: *mut T) {
    let t = *a;
    *a = *b;
    *b = t;
}

unsafe fn move_median_to_first<T: Copy, F: FnMut(&T, &T) -> bool>(
    result: *mut T,
    a: *mut T,
    b: *mut T,
    c: *mut T,
    comp: &mut F,
) {
    if comp(&*a, &*b) {
        if comp(&*b, &*c) {
            iter_swap(result, b);
        } else if comp(&*a, &*c) {
            iter_swap(result, c);
        } else {
            iter_swap(result, a);
        }
    } else if comp(&*a, &*c) {
        iter_swap(result, a);
    } else if comp(&*b, &*c) {
        iter_swap(result, c);
    } else {
        iter_swap(result, b);
    }
}

unsafe fn unguarded_partition<T: Copy, F: FnMut(&T, &T) -> bool>(
    mut first: *mut T,
    mut last: *mut T,
    pivot: *mut T,
    comp: &mut F,
) -> *mut T {
    loop {
        while comp(&*first, &*pivot) {
            first = first.add(1);
        }
        last = last.sub(1);
        while comp(&*pivot, &*last) {
            last = last.sub(1);
        }
        if !(first < last) {
            return first;
        }
        iter_swap(first, last);
        first = first.add(1);
    }
}

unsafe fn unguarded_partition_pivot<T: Copy, F: FnMut(&T, &T) -> bool>(
    first: *mut T,
    last: *mut T,
    comp: &mut F,
) -> *mut T {
    let mid = first.offset(last.offset_from(first) / 2);
    move_median_to_first(first, first.add(1), mid, last.sub(1), comp);
    unguarded_partition(first.add(1), last, first, comp)
}

unsafe fn partial_sort<T: Copy, F: FnMut(&T, &T) -> bool>(first: *mut T, middle: *mut T, last: *mut T, comp: &mut F) {
    // __heap_select
    make_heap(first, middle, comp);
    let mut i = middle;
    while i < last {
        if comp(&*i, &*first) {
            pop_heap(first, middle, i, comp);
        }
        i = i.add(1);
    }
    // __sort_heap
    let mut last = middle;
    while last.offset_from(first) > 1 {
        last = last.sub(1);
        pop_heap(first, last, last, comp);
    }
}

unsafe fn make_heap<T: Copy, F: FnMut(&T, &T) -> bool>(first: *mut T, last: *mut T, comp: &mut F) {
    let len = last.offset_from(first);
    if len < 2 {
        return;
    }
    let mut parent = (len - 2) / 2;
    loop {
        let value = *first.offset(parent);
        adjust_heap(first, parent, len, value, comp);
        if parent == 0 {
            return;
        }
        parent -= 1;
    }
}

unsafe fn pop_heap<T: Copy, F: FnMut(&T, &T) -> bool>(first: *mut T, last: *mut T, result: *mut T, comp: &mut F) {
    let value = *result;
    *result = *first;
    adjust_heap(first, 0, last.offset_from(first), value, comp);
}

unsafe fn adjust_heap<T: Copy, F: FnMut(&T, &T) -> bool>(
    first: *mut T,
    mut hole: isize,
    len: isize,
    value: T,
    comp: &mut F,
) {
    let top = hole;
    let mut second = hole;
    while second < (len - 1) / 2 {
        second = 2 * (second + 1);
        if comp(&*first.offset(second), &*first.offset(second - 1)) {
            second -= 1;
        }
        *first.offset(hole) = *first.offset(second);
        hole = second;
    }
    if (len & 1) == 0 && second == (len - 2) / 2 {
        second = 2 * (second + 1);
        *first.offset(hole) = *first.offset(second - 1);
        hole = second - 1;
    }
    // __push_heap
    let mut parent = (hole - 1) / 2;
    while hole > top && comp(&*first.offset(parent), &value) {
        *first.offset(hole) = *first.offset(parent);
        hole = parent;
        parent = (hole - 1) / 2;
    }
    *first.offset(hole) = value;
}

unsafe fn final_insertion_sort<T: Copy, F: FnMut(&T, &T) -> bool>(first: *mut T, last: *mut T, comp: &mut F) {
    if last.offset_from(first) > S_THRESHOLD {
        insertion_sort(first, first.offset(S_THRESHOLD), comp);
        let mut i = first.offset(S_THRESHOLD);
        while i != last {
            unguarded_linear_insert(i, comp);
            i = i.add(1);
        }
    } else {
        insertion_sort(first, last, comp);
    }
}

unsafe fn insertion_sort<T: Copy, F: FnMut(&T, &T) -> bool>(first: *mut T, last: *mut T, comp: &mut F) {
    if first == last {
        return;
    }
    let mut i = first.add(1);
    while i != last {
        if comp(&*i, &*first) {
            let val = *i;
            core::ptr::copy(first, first.add(1), i.offset_from(first) as usize);
            *first = val;
        } else {
            unguarded_linear_insert(i, comp);
        }
        i = i.add(1);
    }
}

unsafe fn unguarded_linear_insert<T: Copy, F: FnMut(&T, &T) -> bool>(mut last: *mut T, comp: &mut F) {
    let val = *last;
    let mut next = last.sub(1);
    while comp(&val, &*next) {
        *last = *next;
        last = next;
        next = next.sub(1);
    }
    *last = val;
}

// ---------------------------------------------------------------------------
// resort_range / set_sorted_indices

/// A heap buffer from `operator new`, freed (sized) when dropped.
struct HeapBuf {
    p: *mut u8,
    bytes: usize,
}

impl Drop for HeapBuf {
    fn drop(&mut self) {
        if !self.p.is_null() {
            unsafe { operator_delete(self.p, self.bytes) }
        }
    }
}

/// `void SetBase::resort_range(size_t start, size_t end)`
#[export_name = "_ZN5realm7SetBase12resort_rangeEmm"]
pub unsafe extern "C-unwind" fn resort_range(this: *mut u8, start: usize, mut end: usize) {
    if end > v_size(this) {
        end = v_size(this);
    }
    if start >= end {
        return;
    }
    // std::vector<size_t> indices; indices.resize(end - start);
    let n = end - start;
    if n > 0x0fff_ffff_ffff_ffff {
        throw_length_error(c"vector::_M_default_append".as_ptr().cast());
    }
    let buf = HeapBuf { p: operator_new(n * 8), bytes: n * 8 };
    let first = buf.p as *mut usize;
    // std::iota(indices.begin(), indices.end(), 0) (an int counter)
    for i in 0..n {
        *first.add(i) = i as i32 as isize as usize;
    }
    let mut comp = |a: &usize, b: &usize| {
        let vb = v_get_any(this, *b + start);
        let va = v_get_any(this, *a + start);
        mixed_compare(&va, &vb) < 0
    };
    cxx_sort(first, first.add(n), &mut comp);
    let tree = m_tree(this);
    for i in 0..n {
        let ii = *first.add(i);
        if ii != i {
            tree_swap(tree, i + start, start + ii);
            // std::find(indices.begin() + i, indices.end(), i)
            let mut j = i;
            while j < n && *first.add(j) != i {
                j += 1;
            }
            *first.add(j) = ii;
            *first.add(i) = i;
        }
    }
    drop(buf);
}

/// `void set_sorted_indices(size_t sz, std::vector<size_t>& indices, bool ascending)`
#[export_name = "_ZN5realm18set_sorted_indicesEmRSt6vectorImSaImEEb"]
pub unsafe extern "C-unwind" fn set_sorted_indices(sz: usize, indices: *mut u8, ascending: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let ascending: bool = ascending as u8 != 0;
    // indices.resize(sz)
    let start: *mut usize = rd(indices, 0);
    let finish: *mut usize = rd(indices, 8);
    let eos: *mut usize = rd(indices, 16);
    let size = finish.offset_from(start) as usize;
    if sz > size {
        let add = sz - size;
        let avail = eos.offset_from(finish) as usize;
        if avail >= add {
            core::ptr::write_bytes(finish, 0, add);
            wr(indices, 8, finish.add(add));
        } else {
            const MAX: usize = 0x0fff_ffff_ffff_ffff;
            if MAX - size < add {
                throw_length_error(c"vector::_M_default_append".as_ptr().cast());
            }
            let mut len = size + core::cmp::max(size, add);
            if len > MAX {
                len = MAX;
            }
            let nb = operator_new(len * 8) as *mut usize;
            core::ptr::write_bytes(nb.add(size), 0, add);
            if size > 0 {
                core::ptr::copy(start, nb, size);
            }
            if !start.is_null() {
                operator_delete(start.cast(), eos as usize - start as usize);
            }
            wr(indices, 0, nb);
            wr(indices, 8, nb.add(sz));
            wr(indices, 16, nb.add(len));
        }
    } else if sz < size {
        wr(indices, 8, start.add(sz));
    }
    let start: *mut usize = rd(indices, 0);
    let finish: *mut usize = rd(indices, 8);
    let n = finish.offset_from(start) as usize;
    if ascending {
        for i in 0..n {
            *start.add(i) = i as i32 as isize as usize;
        }
    } else {
        for i in 0..n {
            *start.add(n - 1 - i) = i;
        }
    }
}

// ---------------------------------------------------------------------------
// Set algebra

/// A `std::vector<Mixed>` filled by `push_back` (`_M_realloc_append`).
struct MixedVec {
    start: *mut Mixed,
    len: usize,
    cap: usize,
}

impl MixedVec {
    fn new() -> Self {
        MixedVec { start: core::ptr::null_mut(), len: 0, cap: 0 }
    }
    unsafe fn push(&mut self, v: Mixed) {
        if self.len == self.cap {
            const MAX: usize = isize::MAX as usize / 24;
            if MAX - self.len < 1 {
                throw_length_error(c"vector::_M_realloc_append".as_ptr().cast());
            }
            let mut len = self.len + core::cmp::max(self.len, 1);
            if len > MAX {
                len = MAX;
            }
            let nb = operator_new(len * 24) as *mut Mixed;
            nb.add(self.len).write(v);
            if self.len > 0 {
                core::ptr::copy_nonoverlapping(self.start, nb, self.len);
            }
            if !self.start.is_null() {
                operator_delete(self.start.cast(), self.cap * 24);
            }
            self.start = nb;
            self.cap = len;
        } else {
            self.start.add(self.len).write(v);
        }
        self.len += 1;
    }
    unsafe fn at(&self, i: usize) -> Mixed {
        *self.start.add(i)
    }
}

impl Drop for MixedVec {
    fn drop(&mut self) {
        if !self.start.is_null() {
            unsafe { operator_delete(self.start.cast(), self.cap * 24) }
        }
    }
}

/// The foreign range: a `SetBase` through `CollectionIterator` (each
/// dereference is a virtual `get_any`) or the sorted vector from
/// `convert_to_set`.
#[derive(Clone, Copy)]
enum Seq<'a> {
    Coll(*const u8),
    Vec(&'a MixedVec),
}

impl Seq<'_> {
    unsafe fn at(&self, i: usize) -> Mixed {
        match self {
            Seq::Coll(c) => v_get_any(*c, i),
            Seq::Vec(v) => v.at(i),
        }
    }
}

/// `static std::vector<Mixed> convert_to_set(const CollectionBase& rhs)`
unsafe fn convert_to_set(rhs: *const u8) -> MixedVec {
    let n = v_size(rhs);
    if n > 0x0555_5555_5555_5555 {
        throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast());
    }
    let mut v = MixedVec::new();
    if n != 0 {
        v.start = operator_new(n * 24) as *mut Mixed;
        v.cap = n;
    }
    for i in 0..n {
        let m = v_get_any(rhs, i);
        v.start.add(i).write(m);
        v.len = i + 1;
    }
    let first = v.start;
    let last = first.add(v.len);
    cxx_sort(first, last, &mut |a: &Mixed, b: &Mixed| less(a, b));
    // std::unique (operator==, i.e. compare() == 0)
    let eq = |a: *const Mixed, b: *const Mixed| mixed_compare(a, b) == 0;
    let mut new_len = v.len;
    if v.len > 0 {
        // std::adjacent_find
        let mut f = 0usize;
        let mut found = None;
        let mut next = 1usize;
        while next < v.len {
            if eq(first.add(f), first.add(next)) {
                found = Some(f);
                break;
            }
            f = next;
            next += 1;
        }
        if let Some(f) = found {
            let mut dest = f;
            let mut i = f + 1;
            loop {
                i += 1;
                if i >= v.len {
                    break;
                }
                if !eq(first.add(dest), first.add(i)) {
                    dest += 1;
                    *first.add(dest) = *first.add(i);
                }
            }
            new_len = dest + 1;
        }
    }
    v.len = new_len;
    v
}

/// `std::set_difference(a[f1, l1), b[f2, l2), back_inserter(out))`
unsafe fn set_difference(a: Seq, mut f1: usize, l1: usize, b: Seq, mut f2: usize, l2: usize, out: &mut MixedVec) {
    while f1 != l1 && f2 != l2 {
        if less(&a.at(f1), &b.at(f2)) {
            out.push(a.at(f1));
            f1 += 1;
        } else if less(&b.at(f2), &a.at(f1)) {
            f2 += 1;
        } else {
            f1 += 1;
            f2 += 1;
        }
    }
    while f1 != l1 {
        out.push(a.at(f1));
        f1 += 1;
    }
}

/// `std::set_intersection(a[f1, l1), b[f2, l2), back_inserter(out))`
unsafe fn set_intersection(a: Seq, mut f1: usize, l1: usize, b: Seq, mut f2: usize, l2: usize, out: &mut MixedVec) {
    while f1 != l1 && f2 != l2 {
        if less(&a.at(f1), &b.at(f2)) {
            f1 += 1;
        } else if less(&b.at(f2), &a.at(f1)) {
            f2 += 1;
        } else {
            out.push(a.at(f1));
            f1 += 1;
            f2 += 1;
        }
    }
}

/// `std::includes(a[f1, l1), b[f2, l2))`
unsafe fn includes(a: Seq, mut f1: usize, l1: usize, b: Seq, mut f2: usize, l2: usize) -> bool {
    while f1 != l1 && f2 != l2 {
        if less(&b.at(f2), &a.at(f1)) {
            return false;
        }
        if !less(&a.at(f1), &b.at(f2)) {
            f2 += 1;
        }
        f1 += 1;
    }
    f2 == l2
}

/// The inline `CollectionBase::operator==`: same table, owner key and column.
unsafe fn collection_eq(this: *const u8, other: *const u8) -> bool {
    let get_obj = |c: *const u8| {
        let f: unsafe extern "C-unwind" fn(*const u8) -> *const u8 =
            core::mem::transmute(vfn(c, L::CollectionBase_get_obj_VSLOT));
        f(c)
    };
    let get_col_key = |c: *const u8| {
        let f: unsafe extern "C-unwind" fn(*const u8) -> u64 =
            core::mem::transmute(vfn(c, L::CollectionBase_get_col_key_VSLOT));
        f(c)
    };
    let o = get_obj(other);
    let (o_tab, o_ver): (u64, u64) = (rd(o, L::Obj_m_table), rd(o, L::Obj_m_table + 8));
    let t = get_obj(this);
    if rd::<u64>(t, L::Obj_m_table + 8) != o_ver || rd::<u64>(t, L::Obj_m_table) != o_tab {
        return false;
    }
    let o_key: u64 = rd(get_obj(other), L::Obj_m_key);
    if rd::<u64>(get_obj(this), L::Obj_m_key) != o_key {
        return false;
    }
    let o_col = get_col_key(other);
    get_col_key(this) == o_col
}

/// `dynamic_cast<const SetBase*>(&rhs)`
unsafe fn as_set_base(rhs: *const u8) -> *const u8 {
    __dynamic_cast(rhs, &raw const TI_COLLECTION_BASE, &raw const TI_SET_BASE, 0)
}

/// Run `f` on the foreign range: the other set directly, or the sorted,
/// de-duplicated copy of any other collection.
unsafe fn with_other<R>(rhs: *const u8, f: impl FnOnce(Seq, usize) -> R) -> R {
    let other = as_set_base(rhs);
    if !other.is_null() {
        let n = v_size(other);
        f(Seq::Coll(other), n)
    } else {
        let v = convert_to_set(rhs);
        let n = v.len;
        f(Seq::Vec(&v), n)
    }
}

/// `bool SetBase::is_subset_of(const CollectionBase&) const`
#[export_name = "_ZNK5realm7SetBase12is_subset_ofERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn is_subset_of(this: *const u8, rhs: *const u8) -> bool {
    with_other(rhs, |o, n| includes(o, 0, n, Seq::Coll(this), 0, v_size(this)))
}

/// `bool SetBase::is_strict_subset_of(const CollectionBase&) const`
#[export_name = "_ZNK5realm7SetBase19is_strict_subset_ofERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn is_strict_subset_of(this: *const u8, rhs: *const u8) -> bool {
    let other = as_set_base(rhs);
    if !other.is_null() {
        return v_size(this) != v_size(rhs) && {
            let n = v_size(other);
            includes(Seq::Coll(other), 0, n, Seq::Coll(this), 0, v_size(this))
        };
    }
    let v = convert_to_set(rhs);
    v_size(this) != v.len && includes(Seq::Vec(&v), 0, v.len, Seq::Coll(this), 0, v_size(this))
}

/// `bool SetBase::is_superset_of(const CollectionBase&) const`
#[export_name = "_ZNK5realm7SetBase14is_superset_ofERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn is_superset_of(this: *const u8, rhs: *const u8) -> bool {
    with_other(rhs, |o, n| includes(Seq::Coll(this), 0, v_size(this), o, 0, n))
}

/// `bool SetBase::is_strict_superset_of(const CollectionBase&) const`
#[export_name = "_ZNK5realm7SetBase21is_strict_superset_ofERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn is_strict_superset_of(this: *const u8, rhs: *const u8) -> bool {
    let other = as_set_base(rhs);
    if !other.is_null() {
        return v_size(this) != v_size(rhs) && {
            let n = v_size(other);
            includes(Seq::Coll(this), 0, v_size(this), Seq::Coll(other), 0, n)
        };
    }
    let v = convert_to_set(rhs);
    v_size(this) != v.len && includes(Seq::Coll(this), 0, v_size(this), Seq::Vec(&v), 0, v.len)
}

/// `bool SetBase::intersects(const CollectionBase&) const`
#[export_name = "_ZNK5realm7SetBase10intersectsERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn intersects(this: *const u8, rhs: *const u8) -> bool {
    with_other(rhs, |o, last| {
        let mut first = 0usize;
        let mut it = 0usize;
        while it != v_size(this) && first != last {
            let a = v_get_any(this, it);
            let b = o.at(first);
            if less(&a, &b) {
                it += 1;
            } else if less(&o.at(first), &v_get_any(this, it)) {
                first += 1;
            } else {
                return true;
            }
        }
        false
    })
}

/// `bool SetBase::set_equals(const CollectionBase&) const`
#[export_name = "_ZNK5realm7SetBase10set_equalsERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn set_equals(this: *const u8, rhs: *const u8) -> bool {
    let other = as_set_base(rhs);
    if !other.is_null() {
        return v_size(this) == v_size(rhs) && {
            let n = v_size(other);
            includes(Seq::Coll(other), 0, n, Seq::Coll(this), 0, v_size(this))
        };
    }
    let v = convert_to_set(rhs);
    v_size(this) == v.len && includes(Seq::Vec(&v), 0, v.len, Seq::Coll(this), 0, v_size(this))
}

/// `void SetBase::assign_union(const CollectionBase&)`
#[export_name = "_ZN5realm7SetBase12assign_unionERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn assign_union(this: *mut u8, rhs: *const u8) {
    if collection_eq(this, rhs) {
        return;
    }
    with_other(rhs, |o, n| {
        let mut the_diff = MixedVec::new();
        set_difference(o, 0, n, Seq::Coll(this), 0, v_size(this), &mut the_diff);
        for i in 0..the_diff.len {
            v_insert_any(this, the_diff.at(i));
        }
    })
}

/// `void SetBase::assign_intersection(const CollectionBase&)`
#[export_name = "_ZN5realm7SetBase19assign_intersectionERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn assign_intersection(this: *mut u8, rhs: *const u8) {
    if collection_eq(this, rhs) {
        return;
    }
    with_other(rhs, |o, n| {
        let mut intersection = MixedVec::new();
        set_intersection(o, 0, n, Seq::Coll(this), 0, v_size(this), &mut intersection);
        v_clear(this);
        for i in 0..intersection.len {
            v_insert_any(this, intersection.at(i));
        }
    })
}

/// `void SetBase::assign_difference(const CollectionBase&)`
#[export_name = "_ZN5realm7SetBase17assign_differenceERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn assign_difference(this: *mut u8, rhs: *const u8) {
    if collection_eq(this, rhs) {
        v_clear(this);
        return;
    }
    with_other(rhs, |o, n| {
        let mut intersection = MixedVec::new();
        set_intersection(o, 0, n, Seq::Coll(this), 0, v_size(this), &mut intersection);
        for i in 0..intersection.len {
            v_erase_any(this, intersection.at(i));
        }
    })
}

/// `void SetBase::assign_symmetric_difference(const CollectionBase&)`
#[export_name = "_ZN5realm7SetBase27assign_symmetric_differenceERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn assign_symmetric_difference(this: *mut u8, rhs: *const u8) {
    if collection_eq(this, rhs) {
        v_clear(this);
        return;
    }
    with_other(rhs, |o, n| {
        let mut difference = MixedVec::new();
        set_difference(o, 0, n, Seq::Coll(this), 0, v_size(this), &mut difference);
        let mut intersection = MixedVec::new();
        set_intersection(o, 0, n, Seq::Coll(this), 0, v_size(this), &mut intersection);
        for i in 0..intersection.len {
            v_erase_any(this, intersection.at(i));
        }
        for i in 0..difference.len {
            v_insert_any(this, difference.at(i));
        }
        // ~intersection, then ~difference (reverse declaration order)
        drop(intersection);
        drop(difference);
    })
}

// ---------------------------------------------------------------------------
// to_json

/// `CollectionBaseImpl<SetBase>::to_json(std::ostream&, JSONOutputMode,
/// util::FunctionRef<void(const Mixed&)>) const`
#[export_name = "_ZNK5realm18CollectionBaseImplINS_7SetBaseEE7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub unsafe extern "C-unwind" fn to_json(this: *const u8, out: *mut Ostream, mode: i32, fn_: FunctionRef) {
    let put = |s: &[u8]| {
        ostream_insert(out, s.as_ptr(), s.len() as isize);
    };
    if mode == L::JSONOutputMode_xjson_plus {
        put(b"{ \"$set\": ");
    }
    put(b"[");
    let sz = v_size(this);
    for i in 0..sz {
        if i > 0 {
            put(b",");
        }
        let val = v_get_any(this, i);
        if val.is(L::DataType_Link) || val.is(L::DataType_TypedLink) {
            let call: unsafe extern "C-unwind" fn(*mut u8, *const Mixed) = core::mem::transmute(fn_.call);
            call(fn_.obj, &val);
        } else {
            mixed_to_json(&val, out, mode);
        }
    }
    put(b"]");
    if mode == L::JSONOutputMode_xjson_plus {
        put(b"}");
    }
}

// ---------------------------------------------------------------------------
// LnkSet

/// `void LnkSet::remove_target_row(size_t link_ndx)`
#[export_name = "_ZN5realm6LnkSet17remove_target_rowEm"]
pub unsafe extern "C-unwind" fn lnkset_remove_target_row(this: *mut u8, link_ndx: usize) {
    let k = lnkset_get_key(this, link_ndx);
    let set = this.add(L::LnkSet_m_set);
    let t = obj_get_target_table(set.add(L::SetImpl_m_obj_mem + L::ObjCollectionParent_OBJ_BASE), col_key(set));
    table_remove_object(table_ref_arrow(&t), k);
}

/// `void LnkSet::remove_all_target_rows()`
#[export_name = "_ZN5realm6LnkSet22remove_all_target_rowsEv"]
pub unsafe extern "C-unwind" fn lnkset_remove_all_target_rows(this: *mut u8) {
    let set = this.add(L::LnkSet_m_set);
    if set_objkey_update_if_needed(set) != L::UpdateStatus_Detached {
        let tree = m_tree(set);
        let t = obj_get_target_table(set.add(L::SetImpl_m_obj_mem + L::ObjCollectionParent_OBJ_BASE), col_key(set));
        table_batch_erase_rows(table_ref_deref(&t), tree);
    }
}

/// `void LnkSet::to_json(std::ostream&, JSONOutputMode, util::FunctionRef<void(const Mixed&)>) const`
#[export_name = "_ZNK5realm6LnkSet7to_jsonERSoNS_14JSONOutputModeENS_4util11FunctionRefIFvRKNS_5MixedEEEE"]
pub unsafe extern "C-unwind" fn lnkset_to_json(this: *const u8, out: *mut Ostream, mode: i32, fn_: FunctionRef) {
    to_json(this.add(L::LnkSet_m_set), out, mode, fn_)
}
