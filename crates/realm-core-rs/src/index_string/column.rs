//! `ClusterColumn`: the indexed column's values, read through the table's
//! cluster tree.

use core::mem::{offset_of, MaybeUninit};

use super::Value;
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::cluster::cluster_tree_get;
use crate::cluster_tree::{get_real_key, tree_traverse};
use crate::collection_parent::elem::StrE;
use crate::cxx::CxxObj;
use crate::libstdcxx::StdVec;
use crate::lst::Lst;
use crate::obj::{get_any as obj_get_any, Obj};
use crate::types::Mixed;

/// `realm::ClusterColumn`. Having a reference to one says that its tree, if it has one, is
/// that of a table which is attached and has the column.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ClusterColumn {
    tree: *const u8,
    column_key: i64,
    pub(super) tokenize: bool,
    /// The index has the complete strings, and values are not read from the column.
    pub(super) full_word: bool,
}
const _: () = {
    assert!(size_of::<ClusterColumn>() == L::ClusterColumn_SIZE);
    assert!(offset_of!(ClusterColumn, tree) == L::ClusterColumn_m_cluster_tree);
    assert!(offset_of!(ClusterColumn, column_key) == L::ClusterColumn_m_column_key);
    assert!(offset_of!(ClusterColumn, tokenize) == L::ClusterColumn_m_tokenize);
    assert!(offset_of!(ClusterColumn, full_word) == L::ClusterColumn_m_full_word);
};

impl ClusterColumn {
    /// No column, for an inner node. Its key counts as that of a collection.
    pub(super) const NONE: Self = {
        const COL_ATTR_COLLECTION: i64 = 0x0e << 26; // List | Dictionary | Set
        let full_word = L::ColKey_null_value & COL_ATTR_COLLECTION != 0;
        ClusterColumn { tree: core::ptr::null(), column_key: L::ColKey_null_value, tokenize: false, full_word }
    };

    /// `ClusterColumn(tree, column_key, type)`
    ///
    /// # Safety
    /// `tree` must be that of a table that has the column, for as long as the index is used.
    pub(crate) unsafe fn new(tree: *const u8, column_key: i64, fulltext: bool) -> Self {
        const COL_ATTR_COLLECTION: i64 = 0x0e << 26; // List | Dictionary | Set
        let full_word = fulltext | (column_key & COL_ATTR_COLLECTION != 0);
        ClusterColumn { tree, column_key, tokenize: fulltext, full_word }
    }

    /// `m_cluster_tree->get(key)`. Throws if there is no such object.
    fn object(&self, key: i64) -> Obj {
        let mut obj = Obj::null();
        // SAFETY: the tree is that of an attached table.
        unsafe { cluster_tree_get((&raw mut obj).cast(), self.tree, key) }; // Throws
        obj
    }

    /// `get_value(key)`
    pub(super) fn value(&self, key: i64) -> Value<'_> {
        let mut value = Mixed::NULL;
        // SAFETY: the table has the column. A string in it is readable while the table does not
        // change.
        unsafe {
            get_value(&mut value, self, key); // Throws
            Value::new(value)
        }
    }
}

/// `DataType ClusterColumn::get_data_type() const`:
/// `table->get_column_type(m_column_key)`, which is `m_column_key.get_type()`.
///
/// # Safety
/// `this` must be constructed.
#[export_name = "_ZNK5realm13ClusterColumn13get_data_typeEv"]
pub unsafe extern "C" fn get_data_type(this: *const ClusterColumn) -> i32 {
    // SAFETY: same contract.
    let column_key = unsafe { (*this).column_key };
    (column_key as u32 >> 16 & 0x3f) as i32
}

/// `Mixed ClusterColumn::get_value(ObjKey) const`
///
/// # Safety
/// `ret` must be writable, and `this` a column of an attached table.
#[export_name = "_ZNK5realm13ClusterColumn9get_valueENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get_value(ret: *mut Mixed, this: *const ClusterColumn, key: i64) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe {
        let obj = (*this).object(key); // Throws
        obj_get_any(ret, &obj, (*this).column_key) // Throws
    }
}

/// `Lst<String> ClusterColumn::get_list(ObjKey) const`, which is
/// `obj.get_list<String>(m_column_key)`: the constructor `Lst<String>(obj, column_key)`.
///
/// # Safety
/// `ret` must be writable for the list, and `this` a column of an attached table.
#[export_name = "_ZNK5realm13ClusterColumn8get_listENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn get_list(ret: *mut u8, this: *const ClusterColumn, key: i64) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        let obj = (*this).object(key); // Throws
        Lst::<StrE>::construct_with_owner(ret.cast(), &obj, (*this).column_key); // Throws
    }
    ret
}

/// Storage for a `Lst<String>`, and its guard.
pub(super) type LocalList = CxxObj<{ L::LstString_SIZE / 8 }>;

impl ClusterColumn {
    /// `get_list(key)` in `list`, which must stay in place from then on.
    pub(super) fn list<'a>(&self, key: i64, list: &'a mut LocalList) -> &'a Lst<StrE> {
        // SAFETY: the storage has the size of the list, which is destroyed once.
        unsafe {
            get_list(list.ptr(), self, key); // Throws
            list.constructed(|list| Lst::<StrE>::destroy(list.cast()));
            Lst::from_ptr(list.ptr())
        }
    }

    /// `get_all_keys()`
    pub(super) fn all_keys(&self) -> StdVec<i64> {
        let mut keys = MaybeUninit::uninit();
        // SAFETY: the function writes its result, which can move.
        unsafe {
            get_all_keys(keys.as_mut_ptr(), self); // Throws
            keys.assume_init()
        }
    }
}

/// The traverse lambda of `get_all_keys`: push every real key of the cluster.
///
/// # Safety
/// `keys` must be constructed, and `cluster` attached.
unsafe extern "C-unwind" fn all_keys_cb(keys: *mut u8, cluster: *const u8) -> i32 {
    /// `Cluster::node_size()`, called through the vtable (the oracle devirtualises
    /// it only speculatively).
    const NODE_SIZE_VSLOT: usize = 0x48;
    // SAFETY: same contract.
    unsafe {
        let keys = &mut *keys.cast::<StdVec<i64>>();
        let node_size: unsafe extern "C-unwind" fn(*const u8) -> usize = vtable_fn(cluster, NODE_SIZE_VSLOT);
        for ndx in 0..node_size(cluster) {
            keys.push(get_real_key(cluster, ndx)); // Throws
        }
    }
    0 // IteratorControl::AdvanceToNext
}

/// `std::vector<ObjKey> ClusterColumn::get_all_keys() const`
///
/// # Safety
/// `ret` must be writable, and `this` a column of an attached table.
#[export_name = "_ZNK5realm13ClusterColumn12get_all_keysEv"]
pub unsafe extern "C-unwind" fn get_all_keys(ret: *mut StdVec<i64>, this: *const ClusterColumn) -> *mut StdVec<i64> {
    let mut keys = crate::libstdcxx::LocalVec::<i64>::new();
    // SAFETY: same contract. The callback gets a vector.
    unsafe {
        let tree = (*this).tree;
        keys.0.reserve(tree.add(L::ClusterTree_m_size).cast::<usize>().read()); // Throws
        tree_traverse(tree, (&raw mut keys.0).cast(), all_keys_cb as *const ()); // Throws
        ret.write(keys.into_inner());
    }
    ret
}
