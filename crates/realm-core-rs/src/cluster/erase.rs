//! Removing objects from a `Cluster`, with the backlinks that their links have.

use super::{leaf_kind, opposite_table, text, Cluster};
use crate::array::destroy_deep_ref;
use crate::btree::{BTree, Element};
use crate::collection_parent::elem::LinkE;
use crate::dictionary::Dictionary;
use crate::error_codes::code;
use crate::leaf::{Kind, Leaf};
use crate::libstdcxx::LocalVec;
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
    /// `nullify_fwd_links(ndx, state)`: removes the links to the object at `ndx` that `leaf`, which has the backlinks in this
    /// column, knows about.
    pub(crate) fn nullify_links_to(&self, leaf: &Leaf, ndx: usize, col_key: i64) {
        let origin_keys = leaf.backlinks().keys(ndx);
        if origin_keys.is_empty() {
            return;
        }
        let target = ObjLink::new(self.key(ndx), self.table().key());
        let origin_table = opposite_table(self.table(), col_key); // Throws
        let origin_col = get_opposite_column(self.table(), col_key);
        for origin_key in origin_keys {
            if let Some(object) = origin_table.clusters.find(origin_key) {
                object.nullify_link(origin_col, target); // Throws
            }
        }
    }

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
        let mut leaf = self.leaf(col_key);
        if let Leaf::TypedLink(links) = &*leaf {
            let link = links.get(ndx);
            if link.truthy() {
                self.remove_typed_backlink(ndx, col_key, link); // Throws
            }
        }
        leaf.erase(ndx) // Throws
    }

    /// `do_erase_mixed(ndx, col, state)`
    fn erase_mixed(&self, ndx: usize, col_key: i64, state: &mut CascadeState) {
        let mut leaf = self.leaf(col_key);
        let value = leaf.mixed().get(ndx);
        match value.data_type() {
            data_type::TYPED_LINK => {
                self.object(ndx).remove_backlink(col_key, value.link(), state); // Throws
            }
            data_type::LIST => self.clear_list_of_mixed(ndx, col_key, state), // Throws
            data_type::DICTIONARY => self.clear_dictionary(ndx, col_key, state), // Throws
            _ => {}
        }
        leaf.erase(ndx) // Throws
    }

    /// `do_erase_key(ndx, col, state)`
    fn erase_key(&self, ndx: usize, col_key: i64, state: &mut CascadeState) {
        let mut leaf = self.leaf(col_key);
        let key = leaf.array().get(ndx).wrapping_sub(1);
        if key != NULL_KEY {
            let mut keys = LocalVec::new();
            keys.push(key); // Throws
            cluster_remove_backlinks_keys(self.table(), self.key(ndx), col_key, keys.0.as_slice(), state); // Throws
        }
        leaf.erase(ndx) // Throws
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

    /// An accessor of a list or set.
    ///
    /// # Safety
    /// `ref` must be that of a tree of this type in the allocator of this cluster, which must outlive the result.
    pub(crate) unsafe fn values<E: Element>(&self, r#ref: usize) -> BTree<E> {
        // SAFETY: same contract. The allocator of an array is valid.
        unsafe { BTree::at(self.array.allocator(), r#ref) }
    }

    /// Removes a collection with the backlinks of its links.
    fn erase_collection(&self, ndx: usize, col_key: i64, state: &mut CascadeState) {
        let mut refs = self.leaf(col_key);
        let r#ref = refs.array().get_ref(ndx);
        if r#ref != 0 {
            let r#type = col_type(col_key);
            if col_attrs(col_key) & ATTR_DICTIONARY != 0 {
                if matches!(r#type, COL_TYPE_MIXED | COL_TYPE_LINK) {
                    self.clear_dictionary(ndx, col_key, state); // Throws
                }
            } else if r#type == COL_TYPE_LINK {
                // SAFETY: this is the type for the column.
                let keys = unsafe { self.values::<KeyE>(r#ref) }.to_vec();
                if !keys.is_empty() {
                    cluster_remove_backlinks_keys(self.table(), self.key(ndx), col_key, &keys, state); // Throws
                }
            } else if r#type == COL_TYPE_TYPEDLINK {
                // SAFETY: this is the type for the column.
                for link in unsafe { self.values::<LinkE>(r#ref) }.to_vec() {
                    self.remove_typed_backlink(ndx, col_key, link); // Throws
                }
            } else if r#type == COL_TYPE_MIXED {
                self.clear_list_of_mixed(ndx, col_key, state); // Throws
            }
            // SAFETY: nothing uses the collection after this. Its ref is removed below.
            unsafe { destroy_deep_ref(r#ref, self.array.allocator()) };
        }
        refs.erase(ndx); // Throws
    }

    /// `size_t Cluster::erase(RowKey, CascadeState&)`: removes an object, and returns how many are left.
    pub(crate) fn erase(&self, key_value: u64, state: &mut CascadeState) -> usize {
        let ndx = self.get_ndx(key_value, 0);
        if ndx == usize::MAX {
            let args = [Printable::uint(key_value), Printable::uint(self.offset()), text(get_name(self.table()))];
            let format = c"When erasing key '%1' (offset '%2') in '%3'";
            throw_format(Class::KeyNotFound, code::KeyNotFound, format, &args);
        }
        let mut backlink_columns = LocalVec::new();
        for col_key in self.table().all_columns() {
            match leaf_kind(col_key) {
                Some(Kind::Ref) => self.erase_collection(ndx, col_key, state), // Throws
                Some(Kind::Mixed) => self.erase_mixed(ndx, col_key, state), // Throws
                Some(Kind::Key) => self.erase_key(ndx, col_key, state), // Throws
                // The backlinks are needed until all links from self object are removed.
                Some(Kind::Backlink) if state.mode != MODE_NONE => backlink_columns.push(col_key), // Throws
                Some(_) => self.erase_value(ndx, col_key), // Throws
                None => {}
            }
        }
        for col_key in backlink_columns.iter() {
            self.erase_value(ndx, *col_key); // Throws
        }
        if self.keys().is_none() {
            let last = self.compact_len() - 1;
            if ndx == last {
                self.array.set_tagged(0, last as u64); // Throws
                return self.len();
            }
            self.ensure_general_form(); // Throws
        }
        self.change_keys(|keys| keys.remove(ndx)); // Throws
        self.len()
    }

    /// `void Cluster::nullify_incoming_links(RowKey, CascadeState&)`
    pub(crate) fn nullify_incoming_links(&self, key_value: u64) {
        let ndx = self.get_ndx(key_value, 0);
        if ndx == usize::MAX {
            let args = [Printable::uint(key_value), text(get_class_name(self.table()))];
            let format = c"Key '%1' not found in '%2' when nullifying incoming links";
            throw_format(Class::KeyNotFound, code::KeyNotFound, format, &args);
        }
        for col_key in self.table().all_columns().filter(|col_key| col_type(*col_key) == COL_TYPE_BACKLINK) {
            let mut backlinks = self.leaf(col_key);
            // The nodes of the cluster and the leaf are copied first, so that the changes below find them as they stay.
            backlinks.backlinks_mut().copy_on_write(); // Throws
            self.nullify_links_to(&backlinks, ndx, col_key) // Throws
        }
    }
}

/// `static void Cluster::remove_backlinks(const Table*, ObjKey, ColKey, const std::vector<ObjKey>&,
/// CascadeState&)`: removes the backlinks of links in a column for one target table.
pub fn cluster_remove_backlinks_keys(
    origin_table: &Table,
    origin_key: i64,
    origin_col: i64,
    keys: &[i64],
    state: &mut CascadeState,
) {
    let target_table = opposite_table(origin_table, origin_col); // Throws
    let backlink_col = get_opposite_column(origin_table, origin_col);
    let is_strong = target_table.is_embedded();
    for key in keys.iter().copied().filter(|key| *key != NULL_KEY) {
        let tree = tree_for(target_table, key).expect("a table with an unresolved object has tombstones");
        tree.get(key).drop_backlink(backlink_col, origin_key, is_strong, state); // Throws
    }
}

/// `static void Cluster::remove_backlinks(const Table*, ObjKey, ColKey, const std::vector<ObjLink>&,
/// CascadeState&)`: removes the backlinks of links in a column for any target table.
pub fn cluster_remove_backlinks_links(
    origin_table: &Table,
    origin_key: i64,
    origin_col: i64,
    links: &[ObjLink],
    state: &mut CascadeState,
) {
    let group = origin_table.parent_group().expect("the table is in a group");
    for link in links.iter().filter(|link| link.truthy()) {
        let target = group.object(*link); // Throws
        let backlink_col = find_or_add_backlink_column(target.table(), origin_col, origin_table.key()); // Throws
        target.drop_backlink(backlink_col, origin_key, false, state); // Throws
    }
}
