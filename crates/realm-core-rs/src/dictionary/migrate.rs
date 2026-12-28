//! `Dictionary::migrate`: an old file has a cluster tree with a column of keys and one of values.
//! The hash of a key was its object key.

use core::mem::offset_of;

use super::{Dictionary, Keys};
use crate::abi::array::destroy_deep_ref;
use crate::bpt::export;
use crate::cluster::leaf::{Kind, LeafBuf};
use crate::cluster_tree::node::NodeBox;
use crate::cluster_tree::{ClusterTree, Step};
use crate::collection::base::CollectionType;
use crate::cxx::{operator_delete, with_object};
use crate::types::{data_type, Mixed, StringData};
use crate::{array_mixed, array_string};

const VPTR: usize = 0x10;

extern "C" {
    fn realm_rs_dict_vt_cluster_tree() -> *const u8;
}

/// `DictionaryClusterTree`: a cluster tree whose ref is where the owner has that of the dictionary.
#[repr(C)]
struct DictionaryClusterTree {
    tree: ClusterTree,
    /// The `ArrayParent` with the ref.
    owner: *mut u8,
}
const _: () = {
    assert!(offset_of!(DictionaryClusterTree, tree) == 0);
    assert!(offset_of!(DictionaryClusterTree, owner) == 0x30);
    assert!(size_of::<DictionaryClusterTree>() == 0x38);
};

impl DictionaryClusterTree {
    /// `DictionaryClusterTree(owner, alloc, 0)`
    ///
    /// # Safety
    /// `this` must be writable. The other arguments must be valid, and outlive the tree.
    unsafe fn construct(this: *mut Self, owner: *mut u8, alloc: *mut u8) {
        // SAFETY: same contract. The tree has no table. The vptr is that of this class.
        unsafe {
            ClusterTree::construct(this.cast(), core::ptr::null_mut(), alloc, 0);
            this.cast::<*const u8>().write(realm_rs_dict_vt_cluster_tree().add(VPTR));
            (&raw mut (*this).owner).write(owner);
        }
    }

    /// # Safety
    /// `this` must be constructed. It is not used again.
    unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe { ClusterTree::destroy(this.cast()) }
    }
}

impl Dictionary {
    /// `migrate()`
    pub(crate) fn migrate(&self) {
        let old_ref = self.base().collection_ref(CollectionType::Dictionary); // Throws
        if old_ref == 0 {
            return;
        }
        let alloc = self.base().allocator(); // Throws
        // SAFETY: the owner has the ref of a cluster tree, which this frees after its last use. The
        // dictionary outlives the accessor.
        unsafe {
            with_object(
                |tree| DictionaryClusterTree::construct(tree, self.base().array_parent(), alloc),
                DictionaryClusterTree::destroy,
                |old| {
                    assert!(old.tree.init_from_parent(), "the old dictionary is a cluster tree"); // Throws
                    self.base().set_collection_ref(0, CollectionType::Dictionary); // Throws
                    self.ensure_created(); // Throws
                    self.insert_clusters(&old.tree, alloc); // Throws
                    destroy_deep_ref(old_ref, alloc);
                },
            )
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
            let key_leaf = key_storage.construct(Kind::String, alloc).as_ptr();
            let value_leaf = value_storage.construct(Kind::Mixed, alloc).as_ptr();
            clusters.traverse(|cluster| {
                cluster.init_leaf(KEY_COLUMN, key_leaf); // Throws
                cluster.init_leaf(VALUE_COLUMN, value_leaf); // Throws
                for row in 0..cluster.len() {
                    let key: StringData = array_string::get(key_leaf, row);
                    let ndx = super::lower_bound(keys, key); // Throws
                    keys.insert(ndx, key); // Throws
                    let mut value = Mixed::NULL;
                    array_mixed::get(&mut value, value_leaf, row);
                    self.values().insert(ndx, value); // Throws
                }
                Step::Next
            }); // Throws
        }
    }
}

// The members that the vtable of the class has.
export!("realm_rs_dict_dct_d1", unsafe fn(this: *mut DictionaryClusterTree) {
    // SAFETY: C++ destroys the tree once.
    unsafe { DictionaryClusterTree::destroy(this) }
});
export!("realm_rs_dict_dct_d0", unsafe fn(this: *mut DictionaryClusterTree) {
    // SAFETY: C++ deletes the tree once, and has allocated it.
    unsafe {
        DictionaryClusterTree::destroy(this);
        operator_delete(this.cast(), size_of::<DictionaryClusterTree>());
    }
});
type Root = Option<NodeBox>;
// `get_root_from_parent()`
export!("realm_rs_dict_dct_get_root", unsafe fn(root: *mut Root, this: &DictionaryClusterTree) -> *mut Root {
    // SAFETY: `root` is for the result, and the owner outlives the tree.
    unsafe {
        root.write(this.tree.create_root_from_parent(this.owner, this.tree.top_position())); // Throws
        root
    }
});
