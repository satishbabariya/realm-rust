//! `ClusterTree::remove_all_links(CascadeState&)`: removes the backlinks that the links in a table
//! have, and the links to its objects. Then it removes the objects that have lost their last strong
//! link.
//!
//! The links are collected in vectors with the same allocations as in C++.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::handle::{ClusterTree, Step};
use crate::abi::array::LocalArray;
use crate::array_backlink::nullify_fwd_links;
use crate::bplustree::TreeRef;
use crate::bpt::{with_tree, Bpt, Tree};
use crate::cluster::leaf::Leaf;
use crate::cluster::{cluster_remove_backlinks_keys, cluster_remove_backlinks_links, Cluster};
use crate::collection_parent::elem::{LinkE, MixE};
use crate::libstdcxx::LocalVec;
use crate::lst::key::KeyE;
use crate::obj::{CascadeState, NULL_KEY};
use crate::table::columns::{links_to_self, remove_recursive};
use crate::table::{
    col_attrs, col_type, Table, ATTR_COLLECTION, ATTR_DICTIONARY, COL_TYPE_BACKLINK, COL_TYPE_LINK, COL_TYPE_MIXED,
    COL_TYPE_TYPEDLINK,
};
use crate::types::{data_type, Mixed, ObjLink};

/// `void ClusterTree::remove_all_links(CascadeState&)`
#[export_name = "_ZN5realm11ClusterTree16remove_all_linksERNS_12CascadeStateE"]
pub extern "C-unwind" fn tree_remove_all_links(tree: &ClusterTree, state: &mut CascadeState) {
    let table = tree.owner().expect("the tree is that of a table");
    tree.traverse(|cluster| {
        for col_key in table.all_columns() {
            let mut links = ColumnLinks { table, cluster, col_key, state };
            links.remove(); // Throws
        }
        Step::Next
    }); // Throws
    remove_recursive(table, state); // Throws
}

/// The links of the objects in a cluster in one column.
struct ColumnLinks<'a> {
    table: &'a Table,
    cluster: &'a Cluster,
    col_key: i64,
    state: &'a mut CascadeState,
}

/// Adds the link that a value has.
fn push_link(links: &mut LocalVec<ObjLink>, value: Mixed) {
    if value.is_type(data_type::TYPED_LINK) {
        links.push(value.link()); // Throws
    }
}

impl ColumnLinks<'_> {
    /// Removes the backlinks of links from the object at `ndx`.
    fn remove_backlinks(&mut self, ndx: usize, links: &LocalVec<ObjLink>) {
        let key = self.cluster.key(ndx);
        cluster_remove_backlinks_links(self.table, key, self.col_key, &links.0, self.state) // Throws
    }

    /// As [`Self::remove_backlinks`], in a column for one target table.
    fn remove_key_backlinks(&mut self, ndx: usize, keys: &LocalVec<i64>) {
        let key = self.cluster.key(ndx);
        cluster_remove_backlinks_keys(self.table, key, self.col_key, &keys.0, self.state) // Throws
    }

    /// The lambda `remove_link_from_column`.
    fn remove(&mut self) {
        // The links to objects in the same table are removed with the objects.
        if links_to_self(self.table, self.col_key) {
            return;
        }
        let r#type = col_type(self.col_key);
        if !matches!(r#type, COL_TYPE_LINK | COL_TYPE_TYPEDLINK | COL_TYPE_MIXED | COL_TYPE_BACKLINK) {
            return;
        }
        self.cluster.with_leaf(self.col_key, |leaf| {
            for ndx in 0..leaf.len() {
                if col_attrs(self.col_key) & ATTR_COLLECTION != 0 {
                    self.remove_from_collection(leaf, ndx); // Throws
                    continue;
                }
                match r#type {
                    COL_TYPE_LINK => {
                        let key = leaf.array().get(ndx).wrapping_sub(1);
                        if key != NULL_KEY {
                            let mut keys = LocalVec::new();
                            keys.push(key); // Throws
                            self.remove_key_backlinks(ndx, &keys); // Throws
                        }
                    }
                    COL_TYPE_BACKLINK => {
                        // SAFETY: the leaf is of this class and has the object. Its parent is the cluster.
                        unsafe { nullify_fwd_links(leaf.as_ptr(), ndx, self.state) } // Throws
                    }
                    _ => {
                        let is_mixed = r#type == COL_TYPE_MIXED;
                        let value = if is_mixed { leaf.get_mixed(ndx) } else { Mixed::from_link(LinkE::get(leaf, ndx)) };
                        let mut links = LocalVec::new();
                        push_link(&mut links, value); // Throws
                        if !links.is_empty() {
                            self.remove_backlinks(ndx, &links); // Throws
                        }
                    }
                }
            }
        })
    }

    /// The same for a list, set or dictionary, whose ref is in `refs`.
    fn remove_from_collection(&mut self, refs: Leaf<'_>, ndx: usize) {
        let r#ref = refs.array().get_ref(ndx);
        if r#ref == 0 {
            return;
        }
        if col_attrs(self.col_key) & ATTR_DICTIONARY != 0 {
            return self.remove_from_dictionary(refs, ndx); // Throws
        }
        let cluster = self.cluster;
        // SAFETY: each class is the one for the type of the column.
        unsafe {
            match col_type(self.col_key) {
                COL_TYPE_LINK => cluster.with_values(r#ref, |keys: Tree<'_, KeyE>| {
                    if keys.len() > 0 {
                        self.remove_key_backlinks(ndx, &keys.get_all()); // Throws
                    }
                }),
                COL_TYPE_TYPEDLINK => cluster.with_values(r#ref, |links: Tree<'_, LinkE>| {
                    if links.len() > 0 {
                        self.remove_backlinks(ndx, &links.get_all()); // Throws
                    }
                }),
                COL_TYPE_MIXED => cluster.with_values(r#ref, |values: Tree<'_, MixE>| {
                    let mut links = LocalVec::new();
                    for value_ndx in 0..values.len() {
                        push_link(&mut links, values.get(value_ndx)); // Throws
                    }
                    if !links.is_empty() {
                        self.remove_backlinks(ndx, &links); // Throws
                    }
                }),
                _ => {}
            }
        }
    }

    fn remove_from_dictionary(&mut self, refs: Leaf<'_>, ndx: usize) {
        const VALUES: usize = 1;
        let mut links = LocalVec::new();
        let top = LocalArray::with_parent(refs.array(), ndx);
        // SAFETY: the ref is that of the array of a dictionary, which has the values in this slot. The
        // arrays outlive the tree. The function does not use the tree.
        unsafe {
            top.as_ptr().init_from_parent();
            let attach = |values: TreeRef<'_>| {
                values.set_parent(top.as_array_parent(), VALUES);
                values.init_from_parent(); // Throws
            };
            with_tree(top.allocator(), attach, |values: Tree<'_, MixE>| {
                values.for_each(|value, _| push_link(&mut links, value)); // Throws
                if !links.is_empty() {
                    self.remove_backlinks(ndx, &links); // Throws
                }
            })
        }
    }
}
