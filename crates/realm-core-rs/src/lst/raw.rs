//! What the files that do not use the typed lists yet (links.rs, mixed.rs, misc.rs) need: offsets
//! in a list, and calls through raw pointers. It goes when they are converted.

#![allow(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::ListBase;
use crate::abi::layout as L;
use crate::collection::out_of_bounds;
use crate::collection_parent::{rd, wr, M};
pub(crate) use crate::collection_parent::vfn;
use crate::dictionary as dict;
use crate::replication::handle::Replication;

pub(crate) const SIZE: usize = L::LstString_SIZE;
pub(crate) const AP: usize = 0x08;
pub(crate) const OCP: usize = 0x10;
pub(crate) const OBJ: usize = 0x30;
pub(crate) const COL_PARENT: usize = 0x70;
pub(crate) const INDEX: usize = 0x80;
pub(crate) const COL_KEY: usize = 0x88;
pub(crate) const CONTENT_VERSION: usize = 0x90;
pub(crate) const LAST_CONTENT_VERSION: usize = 0x98;
pub(crate) const PARENT_VERSION: usize = 0xa0;
pub(crate) const NULLABLE: usize = 0xa4;
pub(crate) const PARENT: usize = 0xa8;
pub(crate) const ALLOC: usize = 0xb0;
pub(crate) const TREE: usize = L::LstObjKey_m_tree;
const _: () = assert!(SIZE == 0xc0 && TREE == 0xb8 && L::LstDouble_SIZE == SIZE);
const _: () = assert!(L::LnkLst_m_list == 0x28 && L::LnkLst_SIZE == 0x28 + SIZE);
const _: () = assert!(L::ObjCollectionParent_OBJ_BASE == OBJ - OCP);
/// The vtable offsets of the `LstBase` and `ArrayParent` address points.
pub(crate) const VT_MAIN: usize = 0x10;
pub(crate) const VT_AP: usize = 0x190;

pub(crate) const DETACHED: i32 = L::UpdateStatus_Detached;
pub(crate) const UPDATED: i32 = L::UpdateStatus_Updated;
pub(crate) const NO_CHANGE: i32 = 2;
const _: () = assert!(DETACHED == 0 && UPDATED == 1);

pub(crate) const NPOS: usize = usize::MAX;
pub(crate) const COLLECTION_TYPE_LIST: u32 = L::CollectionType_List;

const NODE_SET_PARENT_VSLOT: usize = 0x30;

// `Replication` vtable slots (replication.rs builds the table).
pub(crate) const REPL_LIST_SET: usize = 0x58;
pub(crate) const REPL_LIST_INSERT: usize = 0x60;
pub(crate) const REPL_LIST_MOVE: usize = 0x68;
pub(crate) const REPL_LIST_ERASE: usize = 0x70;
pub(crate) const REPL_LIST_CLEAR: usize = 0x78;

#[inline]
pub(crate) unsafe fn vt_at(table: *const [*const u8; 0], off: usize) -> *const u8 {
    table.cast::<u8>().add(off)
}

#[inline]
pub(crate) unsafe fn tree(this: *const u8) -> *mut u8 {
    rd(this, TREE)
}
#[inline]
pub(crate) unsafe fn col_key(this: *const u8) -> i64 {
    rd(this, COL_KEY)
}

/// `CollectionBase::validate_index(msg, ndx, size)` (inline).
#[inline]
pub(crate) unsafe fn validate_index(this: *const u8, msg: &'static [u8], ndx: usize, size: usize) {
    if ndx >= size {
        out_of_bounds(this, msg.as_ptr(), ndx, size);
    }
}

/// `m_tree->set_parent(this, 0)` on a fresh tree.
pub(crate) unsafe fn tree_set_parent(t: *mut u8, parent: *mut u8) {
    wr::<*mut u8>(t, L::BPlusTreeBase_m_parent, parent);
    wr::<usize>(t, L::BPlusTreeBase_m_ndx_in_parent, 0);
    let root: *mut u8 = rd(t, L::BPlusTreeBase_m_root);
    if !root.is_null() {
        let f: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) = core::mem::transmute(vfn(root, NODE_SET_PARENT_VSLOT));
        f(root, parent, 0);
    }
}

/// `Base::get_collection_ref()`
pub(crate) unsafe fn get_collection_ref(this: *const u8) -> usize {
    let p: *mut u8 = rd(this, PARENT);
    let f: unsafe extern "C-unwind" fn(*const u8, u64, u32) -> usize =
        core::mem::transmute(vfn(p, L::CollectionParent_get_collection_ref_VSLOT));
    f(p, rd(this, INDEX), COLLECTION_TYPE_LIST)
}

/// `Replication` virtuals for lists.
pub(crate) unsafe fn repl_set(repl: *mut u8, this: *const u8, ndx: usize, v: M) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, M) = core::mem::transmute(vfn(repl, REPL_LIST_SET));
    f(repl, this, ndx, v)
}
pub(crate) unsafe fn repl_insert(repl: *mut u8, this: *const u8, ndx: usize, v: M, prior: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, M, usize) =
        core::mem::transmute(vfn(repl, REPL_LIST_INSERT));
    f(repl, this, ndx, v, prior)
}
pub(crate) unsafe fn repl_move(repl: *mut u8, this: *const u8, from: usize, to: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, usize) = core::mem::transmute(vfn(repl, REPL_LIST_MOVE));
    f(repl, this, from, to)
}
pub(crate) unsafe fn repl_erase(repl: *mut u8, this: *const u8, ndx: usize) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, usize) = core::mem::transmute(vfn(repl, REPL_LIST_ERASE));
    f(repl, this, ndx)
}
pub(crate) unsafe fn repl_clear(repl: *mut u8, this: *const u8) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) = core::mem::transmute(vfn(repl, REPL_LIST_CLEAR));
    f(repl, this)
}

pub(crate) unsafe fn cbi_get_replication(this: *const u8) -> *mut u8 {
    dict::get_replication(this)
}
pub(crate) unsafe fn cbi_should_update(this: *mut u8) -> bool {
    ListBase::from_ptr(this).base.should_update()
}
pub(crate) unsafe fn cbi_bump_both_versions(this: *mut u8) {
    ListBase::from_ptr(this).base.bump_both_versions()
}
pub(crate) unsafe fn swap_repl(this: *const u8, repl: *mut u8, ndx1: usize, ndx2: usize) {
    ListBase::from_ptr(this).swap_repl(&*repl.cast::<Replication>(), ndx1, ndx2)
}

/// The default-constructed `Obj` at `o`.
pub(crate) unsafe fn obj_default(o: *mut u8) {
    core::ptr::write_bytes(o, 0, 0x10);
    wr::<i64>(o, 0x10, -1);
    wr::<u64>(o, 0x18, 0);
    wr::<u64>(o, 0x20, 0);
    wr::<i64>(o, 0x28, -1);
    wr::<i64>(o, 0x30, -1);
    wr::<u32>(o, 0x38, 0);
    wr::<u8>(o, 0x3c, 0);
}

#[cold]
pub(crate) unsafe fn unreachable_list_hpp(line: i64) -> ! {
    const LIST_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/list.hpp\0");
    let mut empty = [0usize; 2];
    crate::terminate::terminate(b"Unreachable code\0".as_ptr(), LIST_HPP.as_ptr(), line, &mut empty)
}

pub(crate) const MSG_GET: &[u8] = b"get()\0";
pub(crate) const MSG_SET: &[u8] = b"set()\0";
pub(crate) const MSG_INSERT: &[u8] = b"insert()\0";
pub(crate) const MSG_REMOVE: &[u8] = b"remove()\0";
pub(crate) const MSG_MOVE: &[u8] = b"move()\0";
pub(crate) const MSG_SWAP: &[u8] = b"swap()\0";
