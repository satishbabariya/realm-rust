//! `ClusterNodeInner::dump_objects(int64_t key_offset, std::string lead) const`, which prints the
//! node and all below it for a developer:
//!
//! ```text
//! <lead>node
//! <lead>compact form          (only without a key array)
//! <lead>split: <hex key>      (for each child, then the child itself with a longer lead)
//! ```

