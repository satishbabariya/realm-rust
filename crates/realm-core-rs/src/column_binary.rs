//! Port of `upstream/src/realm/column_binary.cpp`:
//! `BinaryColumn::get_at(size_t ndx, size_t& pos) const noexcept`, the
//! chunked read used for history changesets.
//!
//! `BinaryColumn` is a `BPlusTree<BinaryData>`. Inside the cached leaf
//! range the call goes straight to the leaf cache's `ArrayBinary::get_at`;
//! otherwise `m_root->bptree_access(ndx, func)` runs a lambda capturing
//! `{&value, &pos}` that calls `ArrayBinary::get_at` on the leaf (the
//! `ArrayBinary` base of `LeafNode`). `REALM_ASSERT_3` is compiled out.
//! `FunctionRef` (object pointer, trampoline) travels in two registers.
//!
//! Only sync code calls this, so no trace reaches it; history.cpp links it
//! through object-store's dictionary.o. The unwind probe checks it.

use crate::abi::layout as L;

/// `BinaryData` returned in RAX (data) / RDX (size).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BinaryData {
    pub(crate) data: *const u8,
    pub(crate) size: usize,
}

extern "C" {
    #[link_name = "_ZNK5realm11ArrayBinary6get_atEmRm"]
    fn array_binary_get_at(arr: *const u8, ndx: usize, pos: *mut usize) -> BinaryData;
}

const _: () = assert!(L::BPlusTreeBinary_LeafNode_NODE_BASE == 0);

#[repr(C)]
struct Capture {
    value: *mut BinaryData,
    pos: *mut usize,
}

/// The lambda's `FunctionRef` trampoline: `value = leaf->get_at(ndx, pos)`.
unsafe extern "C-unwind" fn access_cb(obj: *mut u8, node: *mut u8, ndx_in_leaf: usize) {
    let cap = &*(obj as *const Capture);
    let leaf = node.add(L::BPlusTreeBinary_LeafNode_ARRAY_BASE);
    *cap.value = array_binary_get_at(leaf, ndx_in_leaf, cap.pos);
}

unsafe fn vfn(node: *mut u8, slot: usize) -> *const u8 {
    let vt = *(node as *const *const u8);
    *(vt.add(slot) as *const *const u8)
}

#[export_name = "_ZNK5realm12BinaryColumn6get_atEmRm"]
pub unsafe extern "C" fn binary_column_get_at(this: *const u8, ndx: usize, pos: *mut usize) -> BinaryData {
    let b = *(this.add(L::BPlusTreeBase_m_cached_leaf_begin) as *const usize);
    if b <= ndx && ndx < *(this.add(L::BPlusTreeBase_m_cached_leaf_end) as *const usize) {
        let leaf = this.add(L::BPlusTreeBinary_m_leaf_cache + L::BPlusTreeBinary_LeafNode_ARRAY_BASE);
        return array_binary_get_at(leaf, ndx - b, pos);
    }
    let mut value = BinaryData { data: core::ptr::null(), size: 0 };
    let mut cap = Capture { value: &mut value, pos };
    let root = *(this.add(L::BPlusTreeBase_m_root) as *const *mut u8);
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, *mut u8, unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize)) =
        core::mem::transmute(vfn(root, L::BPlusTreeNode_bptree_access_VSLOT));
    f(root, ndx, (&mut cap as *mut Capture).cast(), access_cb);
    value
}
