//! `ClusterNodeInner::dump_objects(int64_t key_offset, std::string lead) const`, which prints the
//! node and all below it for a developer:
//!
//! ```text
//! <lead>node
//! <lead>compact form          (only without a key array)
//! <lead>split: <hex key>      (for each child, then the child itself with a longer lead)
//! ```

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::null_mut;

use super::{
    as_parent, inner_node_size, keys_attached, keys_get, shift, tree_get_node, tree_top, UniqueNode,
    S_FIRST_NODE_INDEX, VS_DUMP_OBJECTS,
};
use crate::abi::array::vtable_fn;
use crate::cxx::with_string;
use crate::libstdcxx::StdString;
use crate::to_string::OStream;

/// # Safety
/// `this` must be an attached inner node of a tree that does not change during the call.
pub(super) unsafe fn dump_inner(this: *const u8, key_offset: i64, lead: &StdString) {
    type DumpObjects = unsafe extern "C-unwind" fn(*const u8, i64, &mut StdString);
    let lead = lead.as_bytes();
    // SAFETY: same contract.
    let (has_keys, len) = unsafe { (keys_attached(this), inner_node_size(this)) };
    OStream::with_cout(|out| {
        out.write(lead).write(b"node").endl();
        if !has_keys {
            out.write(lead).write(b"compact form").endl();
        }
    });
    for ndx in 0..len {
        // SAFETY: same contract. The node has a child with this index.
        let key = unsafe {
            if has_keys {
                keys_get(this, ndx) as i64
            } else {
                // The C++ shifts an `unsigned`.
                i64::from((ndx as u32).wrapping_shl(shift(this) as u32))
            }
        }
        .wrapping_add(key_offset);
        OStream::with_cout(|out| {
            out.write(lead).write(b"split: ").hex(key).endl();
        });
        let mut child = UniqueNode(null_mut());
        // SAFETY: as above. The slot has this signature, and the function takes a string by value,
        // which is a reference to one of the caller.
        unsafe {
            tree_get_node(&mut child.0, tree_top(this), as_parent(this.cast_mut()), ndx + S_FIRST_NODE_INDEX); // Throws
            with_string(b"", |child_lead| {
                child_lead.reserve(lead.len() + 3); // Throws
                child_lead.append(lead);
                child_lead.append(b"   ");
                vtable_fn::<DumpObjects>(child.0, VS_DUMP_OBJECTS)(child.0, key, child_lead) // Throws
            });
        }
    }
}
