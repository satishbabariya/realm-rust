//! `Transaction::import_copy_of`: the accessor in this transaction for what an accessor of another
//! transaction stands for. If there is no such object here, the result is empty.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::null_mut;

use crate::abi::layout as L;
use crate::collection::base::CollectionBase;
use crate::group::handle::Group;
use crate::libstdcxx::CxxBox;
use crate::lst::lnk_lst::{self, LnkLst};
use crate::obj_list::{ObjList, ObjListBox};
use crate::obj::collections::{get_listbase_ptr, get_setbase_ptr};
use crate::obj::{is_valid, Obj};
use crate::query::q::query_import_c1;
use crate::set::lnk_set::LnkSet;
use crate::shared_ptr::SharedPtr;
use crate::table::Table;
use crate::table_view::{table_view_import_c1, TableView};
use crate::transaction::Transaction;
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
pub(crate) unsafe fn import_obj_list(transaction: &Group, original: Option<&ObjList>) -> Option<ObjListBox> {
    let original = original?;
    // SAFETY: same contract. The collections are new.
    unsafe {
        // Throws
        let collection = match import_obj(transaction, &original.owning_obj()) {
            Some(obj) => obj.link_collection(original.owning_col_key()),
            None => LnkLst::new_unique_empty().cast::<u8>().add(lnk_lst::OBJ_LIST),
        };
        ObjListBox::from_raw(collection)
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
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn import_copy_of_obj(ret: *mut Obj, this: *mut u8, original: *const Obj) -> *mut Obj {
    // SAFETY: same contract.
    unsafe {
        ret.write(import_obj(transaction(this), original).unwrap_or(Obj::null())); // Throws
    }
    ret
}

/// `TableRef Transaction::import_copy_of(ConstTableRef original)`
///
/// # Safety
/// `this` must be a transaction. If the ref is valid, its table must be alive.
#[export_name = "_ZN5realm11Transaction14import_copy_ofENS_13ConstTableRefE"]
pub unsafe extern "C-unwind" fn import_copy_of_table(this: *mut u8, table: *mut u8, version: u64) -> TableRef {
    // SAFETY: same contract.
    unsafe { transaction(this).table_ref(key_of(&TableRef { table, version })) } // Throws
}

/// `LnkLst Transaction::import_copy_of(const LnkLst& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` a list. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_6LnkLstE"]
pub unsafe extern "C-unwind" fn import_copy_of_lnklst(
    ret: *mut LnkLst,
    this: *mut u8,
    original: *const u8,
) -> *mut LnkLst {
    // SAFETY: same contract. The list stays where the caller wants it.
    unsafe {
        let original = LnkLst::from_ptr(original);
        // Throws
        match import_obj(transaction(this), original.obj()) {
            Some(obj) => LnkLst::construct_with_owner(ret, &obj, original.col_key()),
            None => LnkLst::construct_empty(ret),
        }
    }
    ret
}

/// Gives `ret` the collection that `get` makes for the column of `original` in the object of this
/// transaction, or null.
///
/// # Safety
/// `this` must be a transaction, and `original` a collection. `get` must construct a pointer in its
/// first argument, for the object in the second.
unsafe fn import_collection(
    ret: *mut *mut u8,
    this: *mut u8,
    original: *const u8,
    get: unsafe extern "C-unwind" fn(*mut *mut u8, *const Obj, i64) -> *mut *mut u8,
) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe {
        let original = CollectionBase::from_ptr(original);
        // Throws
        match import_obj(transaction(this), original.obj_ptr()) {
            Some(obj) => get(ret, &obj, original.col_key()),
            None => {
                ret.write(null_mut());
                ret
            }
        }
    }
}

/// `LstBasePtr Transaction::import_copy_of(const LstBase& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` a list. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_7LstBaseE"]
pub unsafe extern "C-unwind" fn import_copy_of_lstbase(
    ret: *mut *mut u8,
    this: *mut u8,
    original: *const u8,
) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe { import_collection(ret, this, original, get_listbase_ptr) } // Throws
}

/// `SetBasePtr Transaction::import_copy_of(const SetBase& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` a set. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_7SetBaseE"]
pub unsafe extern "C-unwind" fn import_copy_of_setbase(
    ret: *mut *mut u8,
    this: *mut u8,
    original: *const u8,
) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe { import_collection(ret, this, original, get_setbase_ptr) } // Throws
}

/// `CollectionBasePtr Transaction::import_copy_of(const CollectionBase& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` a collection. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn import_copy_of_collection(
    ret: *mut SharedPtr,
    this: *mut u8,
    original: *const u8,
) -> *mut SharedPtr {
    // SAFETY: same contract. The path is a vector.
    unsafe {
        let original = CollectionBase::from_ptr(original);
        // Throws
        match import_obj(transaction(this), original.obj_ptr()) {
            Some(obj) => {
                let path = original.short_path();
                ret.write(obj.collection_at(&path));
            }
            None => ret.write(SharedPtr::null()),
        }
    }
    ret
}

/// `LnkLstPtr Transaction::import_copy_of(const LnkLstPtr& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` have null or a list. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKSt10unique_ptrINS_6LnkLstESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn import_copy_of_lnklst_ptr(
    ret: *mut *mut LnkLst,
    this: *mut u8,
    original: *const *const LnkLst,
) -> *mut *mut LnkLst {
    // SAFETY: same contract.
    unsafe {
        let copy = (*original).as_ref().map(|original| {
            // Throws
            match import_obj(transaction(this), original.obj()) {
                Some(obj) => LnkLst::new_unique(&obj, original.col_key()),
                None => LnkLst::new_unique_empty(),
            }
        });
        ret.write(copy.unwrap_or(null_mut()));
    }
    ret
}

/// `LnkSetPtr Transaction::import_copy_of(const LnkSetPtr& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` have null or a set. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKSt10unique_ptrINS_6LnkSetESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn import_copy_of_lnkset_ptr(
    ret: *mut *mut LnkSet,
    this: *mut u8,
    original: *const *const LnkSet,
) -> *mut *mut LnkSet {
    // SAFETY: same contract.
    unsafe {
        let copy = (*original).as_ref().map(|original| {
            // Throws
            match import_obj(transaction(this), original.obj()) {
                Some(obj) => LnkSet::new_unique(&obj, original.col_key()),
                None => LnkSet::new_unique_empty(),
            }
        });
        ret.write(copy.unwrap_or(null_mut()));
    }
    ret
}

/// `LinkCollectionPtr Transaction::import_copy_of(const LinkCollectionPtr& original)`
///
/// # Safety
/// `this` must be a transaction, and `original` have null or an `ObjList`. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERKSt10unique_ptrINS_7ObjListESt14default_deleteIS2_EE"]
pub unsafe extern "C-unwind" fn import_copy_of_obj_list_ptr(
    ret: *mut *mut u8,
    this: *mut u8,
    original: *const *mut u8,
) -> *mut *mut u8 {
    // SAFETY: same contract.
    unsafe {
        let copy = import_obj_list(transaction(this), ObjList::from_ptr(*original)); // Throws
        ret.write(copy.map_or(null_mut(), ObjListBox::into_raw));
    }
    ret
}

/// `std::unique_ptr<Query> Transaction::import_copy_of(Query& query, PayloadPolicy policy)`
///
/// # Safety
/// `this` must be a transaction, and `query` a query. `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERNS_5QueryENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn import_copy_of_query(
    ret: *mut *mut u8,
    this: *mut u8,
    query: *mut u8,
    policy: i32,
) -> *mut *mut u8 {
    // SAFETY: same contract. This constructs a query.
    unsafe {
        let copy = CxxBox::construct(|copy: *mut [u64; L::Query_SIZE / 8]| {
            query_import_c1(copy.cast(), query, this, policy); // Throws
        });
        ret.write(copy.into_raw().cast());
    }
    ret
}

/// `std::unique_ptr<TableView> Transaction::import_copy_of(TableView& tv, PayloadPolicy policy)`
///
/// # Safety
/// `ret` must be writable.
#[export_name = "_ZN5realm11Transaction14import_copy_ofERNS_9TableViewENS_13PayloadPolicyE"]
pub unsafe extern "C-unwind" fn import_copy_of_table_view(
    ret: *mut *mut TableView,
    this: &Transaction,
    view: &TableView,
    policy: i32,
) -> *mut *mut TableView {
    // SAFETY: same contract. This constructs a view.
    unsafe {
        let copy = CxxBox::construct(|copy| table_view_import_c1(copy, view, this, policy)); // Throws
        ret.write(copy.into_raw());
    }
    ret
}
