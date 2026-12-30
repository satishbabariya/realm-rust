//! The C++ names of the members of [`ClusterTree`].

use super::{ClusterTree, FunctionRef, ReturnedRoot};
use crate::obj::State;
use crate::types::TableRef;

/// `std::unique_ptr<ClusterNode> get_root_from_parent()`, which is virtual.
#[export_name = "_ZN5realm11ClusterTree20get_root_from_parentEv"]
pub extern "C-unwind" fn tree_get_root_from_parent<'a>(
    ret: &'a mut ReturnedRoot,
    this: &ClusterTree,
) -> &'a mut ReturnedRoot {
    let parent = this.table().top.as_array_parent();
    // SAFETY: the top array of the table has the ref in this slot.
    ret.write(unsafe { this.create_root_from_parent(parent, this.top_position()) }); // Throws
    ret
}

#[export_name = "_ZNK5realm11ClusterTree8is_validENS_6ObjKeyE"]
pub extern "C" fn tree_is_valid(this: &ClusterTree, key: i64) -> bool {
    this.contains(key)
}
/// `ClusterNode::State get(size_t ndx, ObjKey& k) const`
#[export_name = "_ZNK5realm11ClusterTree3getEmRNS_6ObjKeyE"]
pub extern "C-unwind" fn tree_get(this: &ClusterTree, ndx: usize, key: &mut i64) -> State {
    let state;
    (*key, state) = this.state_at(ndx); // Throws
    state
}
#[export_name = "_ZNK5realm11ClusterTree7get_ndxENS_6ObjKeyE"]
pub extern "C" fn tree_get_ndx(this: &ClusterTree, key: i64) -> usize {
    this.index_of(key).unwrap_or(usize::MAX)
}
/// `bool traverse(TraverseFunction) const`
#[export_name = "_ZNK5realm11ClusterTree8traverseENS_4util11FunctionRefIFNS_15IteratorControlEPKNS_7ClusterEEEE"]
pub extern "C-unwind" fn tree_traverse(this: &ClusterTree, visit: FunctionRef<i32>) -> bool {
    this.traverse(|cluster| visit.step(cluster)) // Throws
}
#[export_name = "_ZNK5realm11ClusterTree13get_table_refEv"]
pub extern "C" fn tree_get_table_ref(this: &ClusterTree) -> TableRef {
    this.table_ref()
}
