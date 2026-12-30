//! `Dictionary::migrate`: an old file has a cluster tree with a column of keys and one of values.
//! The hash of a key was its object key.

use super::{Dictionary, Keys};
use crate::abi::array::destroy_deep_ref;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster_tree::{ClusterTree, Step};
use crate::collection::base::CollectionType;
use crate::types::{data_type, StringData};
use crate::array_string;

impl Dictionary {
    /// `migrate()`
    pub(crate) fn migrate(&self) {
        let old_ref = self.base().collection_ref(CollectionType::Dictionary); // Throws
        if old_ref == 0 {
            return;
        }
        let alloc = self.base().allocator(); // Throws
        // SAFETY: the owner has the ref of a cluster tree, which this frees after its last use. The tree has
        // no table. The dictionary outlives the accessor.
        unsafe {
            let old = ClusterTree::new(core::ptr::null_mut(), alloc, 0);
            assert!(old.init_from(self.base().array_parent()), "the old dictionary is a cluster tree"); // Throws
            self.base().set_collection_ref(0, CollectionType::Dictionary); // Throws
            self.ensure_created(); // Throws
            self.insert_clusters(&old, alloc); // Throws
            destroy_deep_ref(old_ref, alloc);
        }
    }

    /// Inserts the entries of a cluster tree, whose keys are not in the dictionary.
    ///
    /// # Safety
    /// The tree must be attached, and have a column of strings and one of `Mixed`.
    unsafe fn insert_clusters(&self, clusters: &ClusterTree, alloc: *mut u8) {
        const KEY_COLUMN: i64 = (data_type::STRING as i64) << 16;
        const VALUE_COLUMN: i64 = 1 | (6 as i64) << 16;
        let Keys::Str(keys) = self.keys() else { unreachable!("the keys in an old file are strings") };
        let (mut key_storage, mut value_storage) = (LeafBuf::new(), LeafBuf::new());
        // SAFETY: same contract. The leaves have the types of the columns, and stay in place. What a
        // value points to is in the old tree, which does not change.
        unsafe {
            let key_leaf = key_storage.construct(Kind::String, alloc);
            let value_leaf = value_storage.construct(Kind::Mixed, alloc);
            clusters.traverse(|cluster| {
                cluster.init_leaf(KEY_COLUMN, key_leaf); // Throws
                cluster.init_leaf(VALUE_COLUMN, value_leaf); // Throws
                for row in 0..cluster.len() {
                    let key: StringData = array_string::get(key_leaf.as_ptr(), row);
                    let ndx = super::lower_bound(keys, key); // Throws
                    keys.insert(ndx, key); // Throws
                    self.values().insert(ndx, value_leaf.get_mixed(row)); // Throws
                }
                Step::Next
            }); // Throws
        }
    }
}
