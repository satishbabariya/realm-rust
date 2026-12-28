//! The inline members of `BPlusTree<ObjKey>` and its `LeafNode` (bplustree.hpp), the tree of a
//! `LnkLst` and a `LnkSet`, and of `BPlusTreeLeaf`. thread_safe_reference.cpp.o was the last C++
//! object to define them. The bodies are those of the other element types (bpt/exports.rs).
//!
//! The leaf is a `BPlusTreeLeaf` (16 bytes) and then an `ArrayKeyBase<0>`, whose `Array` is at 24
//! and whose `ArrayParent` is at 80: the thunks get these bases.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::lst::KeyE;

bpt_fn!(KeyE, cache_leaf, "_ZN5realm9BPlusTreeINS_6ObjKeyEE10cache_leafENS_6MemRefE");
bpt_fn!(KeyE, clear, "_ZN5realm9BPlusTreeINS_6ObjKeyEE5clearEv");
bpt_fn!(KeyE, create_leaf_node, "_ZN5realm9BPlusTreeINS_6ObjKeyEE16create_leaf_nodeEv");
bpt_fn!(KeyE, d0, "_ZN5realm9BPlusTreeINS_6ObjKeyEED0Ev");
bpt_fn!(KeyE, d1, "_ZN5realm9BPlusTreeINS_6ObjKeyEED1Ev");
bpt_fn!(KeyE, erase, "_ZN5realm9BPlusTreeINS_6ObjKeyEE5eraseEm");
bpt_fn!(KeyE, init_leaf_node, "_ZN5realm9BPlusTreeINS_6ObjKeyEE14init_leaf_nodeEm");
bpt_fn!(KeyE, leaf_d0, "_ZN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD0Ev");
bpt_fn!(KeyE, leaf_d1, "_ZN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD1Ev");
bpt_fn!(KeyE, leaf_get_ref, "_ZNK5realm9BPlusTreeINS_6ObjKeyEE8LeafNode7get_refEv");
bpt_fn!(KeyE, leaf_init_from_ref, "_ZN5realm9BPlusTreeINS_6ObjKeyEE8LeafNode13init_from_refEm");
bpt_fn!(KeyE, leaf_move, "_ZN5realm9BPlusTreeINS_6ObjKeyEE8LeafNode4moveEPNS_13BPlusTreeNodeEml");
bpt_fn!(KeyE, leaf_set_parent, "_ZN5realm9BPlusTreeINS_6ObjKeyEE8LeafNode13bp_set_parentEPNS_11ArrayParentEm");
bpt_fn!(KeyE, leaf_size, "_ZNK5realm9BPlusTreeINS_6ObjKeyEE8LeafNode13get_node_sizeEv");
bpt_fn!(KeyE, leaf_size, "_ZNK5realm9BPlusTreeINS_6ObjKeyEE8LeafNode13get_tree_sizeEv");
bpt_fn!(KeyE, leaf_update_parent, "_ZN5realm9BPlusTreeINS_6ObjKeyEE8LeafNode13update_parentEv");
bpt_fn!(KeyE, leaf_verify, "_ZNK5realm9BPlusTreeINS_6ObjKeyEE8LeafNode6verifyEv");
bpt_fn!(KeyE, replace_root, "_ZN5realm9BPlusTreeINS_6ObjKeyEE12replace_rootESt10unique_ptrINS_13BPlusTreeNodeESt14default_deleteIS4_EE");
bpt_fn!(KeyE, swap, "_ZN5realm9BPlusTreeINS_6ObjKeyEE4swapEmm");
bpt_fn!(KeyE, thunk_leaf_d0, 16, "_ZThn16_N5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD0Ev");
bpt_fn!(KeyE, thunk_leaf_d0, 24, "_ZThn24_N5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD0Ev");
bpt_fn!(KeyE, thunk_leaf_d0, 80, "_ZThn80_N5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD0Ev");
bpt_fn!(KeyE, thunk_leaf_d1, 16, "_ZThn16_N5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD1Ev");
bpt_fn!(KeyE, thunk_leaf_d1, 24, "_ZThn24_N5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD1Ev");
bpt_fn!(KeyE, thunk_leaf_d1, 80, "_ZThn80_N5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeD1Ev");
bpt_fn!(KeyE, thunk_leaf_init_from_ref, 16, "_ZThn16_N5realm9BPlusTreeINS_6ObjKeyEE8LeafNode13init_from_refEm");

// `BPlusTreeLeaf`: a leaf is a leaf, and it is compact.
export!("_ZNK5realm13BPlusTreeLeaf7is_leafEv", noexcept fn(_this: *const u8) -> bool { true });
export!("_ZNK5realm13BPlusTreeLeaf10is_compactEv", noexcept fn(_this: *const u8) -> bool { true });
