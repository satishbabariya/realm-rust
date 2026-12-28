//! Removing objects from a `Cluster`, with the backlinks that their links have.

use super::leaf::{Kind, Leaf};
use super::{cluster_get_ndx, leaf_kind, opposite_table, text, Cluster};
use crate::abi::array::destroy_deep_ref;
use crate::array_backlink::nullify_fwd_links;
use crate::bplustree::{base_init_from_ref, TreeRef};
use crate::bpt::{with_tree, Bpt, Tree};
use crate::collection_parent::elem::LinkE;
use crate::dictionary::Dictionary;
use crate::error_codes::code;
use crate::libstdcxx::{LocalVec, StdVec};
use crate::lst::key::KeyE;
use crate::lst::mixed::LstMixed;
use crate::obj::backlinks::tree_for;
use crate::obj::{CascadeState, Obj, MODE_NONE, NULL_KEY};
use crate::table::columns::{find_backlink_column, find_or_add_backlink_column, get_opposite_column};
use crate::table::objects::{get_class_name, get_name};
use crate::table::{
    col_attrs, col_type, Table, ATTR_DICTIONARY, COL_TYPE_BACKLINK, COL_TYPE_LINK, COL_TYPE_MIXED, COL_TYPE_TYPEDLINK,
};
use crate::throw::{throw_format, Class};
use crate::types::{data_type, ObjLink, Printable};

impl Cluster {
    /// The object at `ndx`.
    fn object(&self, ndx: usize) -> Obj {
        // SAFETY: this is the cluster of the object. The table outlives the use of it.
        unsafe { Obj::new(self.table().own_ref(), self.array.mem(), self.key(ndx), ndx) } // Throws
    }

    /// Removes the backlink of a link that the object at `ndx` has in a column for typed links.
    fn remove_typed_backlink(&self, ndx: usize, col_key: i64, link: ObjLink) {
        let target = self.group().object(link); // Throws
        let backlink_col = find_backlink_column(target.table(), col_key, self.table().key()); // Throws
        target.remove_one_backlink(backlink_col, self.key(ndx)); // Throws
    }

    /// `do_erase<T>(ndx, col)`
    fn erase_value(&self, ndx: usize, col_key: i64) {
        self.with_leaf(col_key, |leaf| {
            if leaf.kind() == Kind::TypedLink {
                let link = LinkE::get(leaf, ndx);
                if link.truthy() {
                    self.remove_typed_backlink(ndx, col_key, link); // Throws
                }
            }
            leaf.erase(ndx); // Throws
        })
    }

    /// `do_erase_mixed(ndx, col, state)`
    fn erase_mixed(&self, ndx: usize, col_key: i64, state: &mut CascadeState) {
        self.with_leaf(col_key, |leaf| {
            let value = leaf.get_mixed(ndx);
            match value.data_type() {
                data_type::TYPED_LINK => {
                    self.object(ndx).remove_backlink(col_key, value.link(), state); // Throws
                }
                data_type::LIST => self.clear_list_of_mixed(ndx, col_key, state), // Throws
                data_type::DICTIONARY => self.clear_dictionary(ndx, col_key, state), // Throws
                _ => {}
            }
            leaf.erase(ndx); // Throws
        })
    }

    /// `do_erase_key(ndx, col, state)`
    fn erase_key(&self, ndx: usize, col_key: i64, state: &mut CascadeState) {
        self.with_leaf(col_key, |leaf| {
            let key = leaf.array().get(ndx).wrapping_sub(1);
            if key != NULL_KEY {
                let mut keys = LocalVec::new();
                keys.push(key); // Throws
                cluster_remove_backlinks_keys(self.table(), self.key(ndx), col_key, &keys.0, state); // Throws
            }
            leaf.erase(ndx); // Throws
        })
    }

    /// Removes the backlinks of the links in a dictionary.
    fn clear_dictionary(&self, ndx: usize, col_key: i64, state: &mut CascadeState) {
        Dictionary::with_owner(&self.object(ndx), col_key, |dictionary| {
            dictionary.remove_backlinks(state);
        }) // Throws
    }

    /// Removes the backlinks of the links in a list of mixed values.
    fn clear_list_of_mixed(&self, ndx: usize, col_key: i64, state: &mut CascadeState) {
        LstMixed::with_owner(&self.object(ndx), col_key, |list| {
            list.remove_backlinks(state);
        }) // Throws
    }

    /// Runs `f` with an accessor of a list or set, which has the ref `ref`.
    ///
    /// # Safety
    /// `ref` must be that of a `BPlusTree<E>` in the allocator of this cluster.
    pub(crate) unsafe fn with_values<E: Bpt, R>(&self, r#ref: usize, f: impl FnOnce(Tree<'_, E>) -> R) -> R {
        // SAFETY: same contract.
        let attach = |tree: TreeRef<'_>| unsafe { base_init_from_ref(tree, r#ref) };
        // SAFETY: same contract. The allocator of an array is valid.
        unsafe { with_tree(self.array.allocator(), attach, f) } // Throws
    }

    /// Removes a collection, whose ref is in `refs`, with the backlinks of its links.
    fn erase_collection(&self, refs: Leaf<'_>, ndx: usize, col_key: i64, state: &mut CascadeState) {
        let r#ref = refs.array().get_ref(ndx);
        if r#ref != 0 {
            let r#type = col_type(col_key);
            if col_attrs(col_key) & ATTR_DICTIONARY != 0 {
                if matches!(r#type, COL_TYPE_MIXED | COL_TYPE_LINK) {
                    self.clear_dictionary(ndx, col_key, state); // Throws
                }
            } else if r#type == COL_TYPE_LINK {
                let remove = |links: Tree<'_, KeyE>| {
                    if links.len() > 0 {
                        let keys = links.get_all(); // Throws
                        cluster_remove_backlinks_keys(self.table(), self.key(ndx), col_key, &keys.0, state);
                        // Throws
                    }
                };
                // SAFETY: this is the class for the column.
                unsafe { self.with_values(r#ref, remove) } // Throws
            } else if r#type == COL_TYPE_TYPEDLINK {
                let remove = |links: Tree<'_, LinkE>| {
                    let mut link_ndx = 0;
                    while link_ndx < links.len() {
                        self.remove_typed_backlink(ndx, col_key, links.get(link_ndx)); // Throws
                        link_ndx += 1;
                    }
                };
                // SAFETY: this is the class for the column.
                unsafe { self.with_values(r#ref, remove) } // Throws
            } else if r#type == COL_TYPE_MIXED {
                self.clear_list_of_mixed(ndx, col_key, state); // Throws
            }
            // SAFETY: nothing uses the collection after this. Its ref is removed below.
            unsafe { destroy_deep_ref(r#ref, self.array.allocator()) };
        }
        refs.erase(ndx); // Throws
    }
}

/// `size_t Cluster::erase(RowKey, CascadeState&)`: removes an object, and returns how many are left.
#[export_name = "_ZN5realm7Cluster5eraseENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub extern "C-unwind" fn cluster_erase(this: &Cluster, key_value: u64, state: &mut CascadeState) -> usize {
    let ndx = cluster_get_ndx(this, key_value, 0);
    if ndx == usize::MAX {
        let args = [Printable::uint(key_value), Printable::uint(this.offset()), text(get_name(this.table()))];
        let format = c"When erasing key '%1' (offset '%2') in '%3'";
        throw_format(Class::KeyNotFound, code::KeyNotFound, format, &args);
    }
    let mut backlink_columns = LocalVec::new();
    for col_key in this.table().all_columns() {
        match leaf_kind(col_key) {
            Some(Kind::Ref) => {
                this.with_leaf(col_key, |refs| this.erase_collection(refs, ndx, col_key, state)); // Throws
            }
            Some(Kind::Mixed) => this.erase_mixed(ndx, col_key, state), // Throws
            Some(Kind::Key) => this.erase_key(ndx, col_key, state), // Throws
            // The backlinks are needed until all links from this object are removed.
            Some(Kind::Backlink) if state.mode != MODE_NONE => backlink_columns.push(col_key), // Throws
            Some(_) => this.erase_value(ndx, col_key), // Throws
            None => {}
        }
    }
    for col_key in backlink_columns.iter() {
        this.erase_value(ndx, *col_key); // Throws
    }
    if this.keys().is_none() {
        let last = this.compact_len() - 1;
        if ndx == last {
            this.array.set_tagged(0, last as u64); // Throws
            return this.len();
        }
        this.ensure_general_form(); // Throws
    }
    this.keys.remove(ndx); // Throws
    this.len()
}

/// `void Cluster::nullify_incoming_links(RowKey, CascadeState&)`
#[export_name = "_ZN5realm7Cluster22nullify_incoming_linksENS_11ClusterNode6RowKeyERNS_12CascadeStateE"]
pub extern "C-unwind" fn cluster_nullify_incoming_links(this: &Cluster, key_value: u64, state: &mut CascadeState) {
    let ndx = cluster_get_ndx(this, key_value, 0);
    if ndx == usize::MAX {
        let args = [Printable::uint(key_value), text(get_class_name(this.table()))];
        let format = c"Key '%1' not found in '%2' when nullifying incoming links";
        throw_format(Class::KeyNotFound, code::KeyNotFound, format, &args);
    }
    for col_key in this.table().all_columns().filter(|col_key| col_type(*col_key) == COL_TYPE_BACKLINK) {
        this.with_leaf(col_key, |backlinks| {
            assert!(ndx < backlinks.len());
            // SAFETY: the leaf is of this class and has the object. Its parent is this cluster.
            unsafe {
                backlinks.array().as_ptr().copy_on_write(); // Throws
                nullify_fwd_links(backlinks.as_ptr(), ndx, state) // Throws
            }
        })
    }
}

/// `static void Cluster::remove_backlinks(const Table*, ObjKey, ColKey, const std::vector<ObjKey>&,
/// CascadeState&)`: removes the backlinks of links in a column for one target table.
#[export_name = "_ZN5realm7Cluster16remove_backlinksEPKNS_5TableENS_6ObjKeyENS_6ColKeyERKSt6vectorIS4_SaIS4_EERNS_12CascadeStateE"]
pub extern "C-unwind" fn cluster_remove_backlinks_keys(
    origin_table: &Table,
    origin_key: i64,
    origin_col: i64,
    keys: &StdVec<i64>,
    state: &mut CascadeState,
) {
    let target_table = opposite_table(origin_table, origin_col); // Throws
    let backlink_col = get_opposite_column(origin_table, origin_col);
    let is_strong = target_table.is_embedded();
    for key in keys.as_slice().iter().copied().filter(|key| *key != NULL_KEY) {
        let tree = tree_for(target_table, key).expect("a table with an unresolved object has tombstones");
        tree.get(key).drop_backlink(backlink_col, origin_key, is_strong, state); // Throws
    }
}

/// `static void Cluster::remove_backlinks(const Table*, ObjKey, ColKey, const std::vector<ObjLink>&,
/// CascadeState&)`: removes the backlinks of links in a column for any target table.
#[export_name = "_ZN5realm7Cluster16remove_backlinksEPKNS_5TableENS_6ObjKeyENS_6ColKeyERKSt6vectorINS_7ObjLinkESaIS7_EERNS_12CascadeStateE"]
pub extern "C-unwind" fn cluster_remove_backlinks_links(
    origin_table: &Table,
    origin_key: i64,
    origin_col: i64,
    links: &StdVec<ObjLink>,
    state: &mut CascadeState,
) {
    let group = origin_table.parent_group().expect("the table is in a group");
    for link in links.as_slice().iter().filter(|link| link.truthy()) {
        let target = group.object(*link); // Throws
        let backlink_col = find_or_add_backlink_column(target.table(), origin_col, origin_table.key()); // Throws
        target.drop_backlink(backlink_col, origin_key, false, state); // Throws
    }
}
