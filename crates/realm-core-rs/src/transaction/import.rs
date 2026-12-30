//! `Transaction::import_copy_of`: the accessor in this transaction for what an accessor of another
//! transaction stands for. If there is no such object here, the result is empty.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::collection::base::{CollectionBase, CollectionPtr};
use crate::group::Group;
use crate::lst::lnk_lst::LnkLst;
use crate::obj_list::ObjList;
use crate::obj::{is_valid, Obj};
use crate::table::Table;
use crate::types::TableRef;

/// `table->m_key` of a table of another transaction. Throws if there is no such table any more.
///
/// # Safety
/// If the ref is valid, its table must be alive.
unsafe fn key_of(table: &TableRef) -> u32 {
    // SAFETY: same contract.
    unsafe { Table::from_ref(table) }.key() // Throws
}

/// `import_copy_of(original)`
///
/// # Safety
/// `original` must be a constructed `Obj`, whose table is alive if its ref is valid. This updates it.
pub(crate) unsafe fn import_obj(transaction: &Group, original: *const Obj) -> Option<Obj> {
    // SAFETY: same contract. The table that this finds lives as long as the transaction.
    unsafe {
        // Throws
        if !(*original).truthy() || !is_valid(original) {
            return None;
        }
        let key = (*original).key;
        let table = transaction.table_ref(key_of(&(*original).table_ref()));
        let clusters = &Table::from_ref(&table).clusters;
        (key != L::ObjKey_null_value && clusters.contains(key)).then(|| clusters.get(key))
    }
}

/// `import_copy_of(table)`: the table with the same key.
pub(crate) fn import_table(transaction: &Group, table: &Table) -> TableRef {
    transaction.table_ref(table.key()) // Throws
}

/// `import_copy_of(collection)`: the collection of the same object, or an empty one if that does not exist.
///
/// # Safety
/// The object of the collection must be as described for [`import_obj`].
pub(crate) unsafe fn import_obj_list(transaction: &Group, original: Option<&dyn ObjList>) -> Option<Box<dyn ObjList>> {
    let original = original?;
    // SAFETY: same contract.
    match unsafe { import_obj(transaction, &original.owning_obj()) } {
        Some(obj) => obj.link_collection(original.owning_col_key()), // Throws
        None => Some(Box::new(LnkLst::empty())),
    }
}

/// The transaction at `this`.
///
/// # Safety
/// `this` must be a constructed `Transaction` that stays alive during `'a`.
unsafe fn transaction<'a>(this: *const u8) -> &'a Group {
    // SAFETY: same contract. A `Transaction` starts with its `Group`.
    unsafe { Group::from_ptr(this) }.expect("the transaction is not null")
}

/// `Obj Transaction::import_copy_of(const Obj& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` as described for [`import_obj`]. `ret` must be writable.
pub unsafe fn import_copy_of_obj(ret: *mut Obj, this: *mut u8, original: *const Obj) -> *mut Obj {
    // SAFETY: same contract.
    unsafe {
        ret.write(import_obj(transaction(this), original).unwrap_or(Obj::null())); // Throws
    }
    ret
}

/// `import_copy_of(collection)`: the same collection here, or `None` if its object does not exist.
///
/// # Safety
/// The object of the collection must be as described for [`import_obj`].
pub(crate) unsafe fn import_collection(transaction: &Group, original: &dyn CollectionBase) -> Option<CollectionPtr> {
    // SAFETY: same contract.
    let obj = unsafe { import_obj(transaction, &original.obj()) }?; // Throws
    Some(obj.collection_at(&original.short_path())) // Throws
}

