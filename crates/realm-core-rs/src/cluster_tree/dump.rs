//! `ClusterNodeInner::dump_objects(int64_t key_offset, std::string lead) const`, which prints the
//! node and all below it for a developer:
//!
//! ```text
//! <lead>node
//! <lead>compact form          (only without a key array)
//! <lead>split: <hex key>      (for each child, then the child itself with a longer lead)
//! ```

use super::inner::Inner;
use crate::cxx::with_string;
use crate::libstdcxx::StdString;
use crate::to_string::OStream;

pub(super) fn dump_inner(this: &Inner, key_offset: i64, lead: &StdString) {
    let lead = lead.as_bytes();
    OStream::with_cout(|out| {
        out.write(lead).write(b"node").endl();
        if this.keys().is_none() {
            out.write(lead).write(b"compact form").endl();
        }
    });
    for ndx in 0..this.len() {
        // The C++ shifts an `unsigned` in the compact form.
        let offset = if this.keys().is_some() { this.child_offset(ndx) } else { this.child_offset(ndx) as u32 as u64 };
        let key = key_offset.wrapping_add_unsigned(offset);
        OStream::with_cout(|out| {
            out.write(lead).write(b"split: ").hex(key).endl();
        });
        let child = this.new_child(ndx); // Throws
        with_string(b"", |child_lead| {
            child_lead.reserve(lead.len() + 3); // Throws
            child_lead.append(lead);
            child_lead.append(b"   ");
            child.node().dump_objects(key, child_lead) // Throws
        });
    }
}
