//! The C++ names of the members of [`ClusterTree`].

use super::{ClusterTree, ReturnedRoot};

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
