//! `LnkLst::get_sorted_view`, and the constructor of a `TableView` from an `ObjList`.

use core::mem::MaybeUninit;

use super::lnk_lst::{LnkLst, OBJ_LIST};
use crate::abi::layout as L;
use crate::bpt::export;
use crate::cxx::OnUnwind;
use crate::obj::Obj;
use crate::obj_list::ObjListBox;
use crate::table_ref::const_table_ref_bool;
use crate::table_view::{with_sort_descriptor, with_sort_descriptor_copy, TableView};

/// `TableView(std::unique_ptr<ObjList>&& collection)`
///
/// # Safety
/// `this` must be writable. The table of the collection must be alive.
unsafe fn construct_from_collection(this: *mut TableView, collection: ObjListBox) {
    let table = collection.target_table(); // Throws
    // SAFETY: same contract.
    unsafe {
        let tables = if const_table_ref_bool(&table) { &[table][..] } else { &[][..] };
        TableView::construct(this, table, L::ColKey_null_value, Obj::null(), Some(collection), tables); // Throws
    }
}

export!("_ZN5realm9TableViewC1EOSt10unique_ptrINS_7ObjListESt14default_deleteIS2_EE",
    unsafe fn(this: *mut TableView, collection: &mut Option<ObjListBox>) -> *mut TableView {
        // SAFETY: C++ passes memory for a view, and a collection.
        unsafe { construct_from_collection(this, collection.take().expect("there is a collection")) } // Throws
        this
    }
);

impl LnkLst {
    /// `get_sorted_view(order)`
    ///
    /// # Safety
    /// `order` must point to a `SortDescriptor`.
    unsafe fn sorted_view(&self, result: &mut MaybeUninit<TableView>, order: *const u8) {
        let view = result.as_mut_ptr();
        self.update_if_needed(); // Throws
        // SAFETY: same contract. The view stays in place.
        unsafe {
            let copy = self.clone_unique().cast::<u8>().add(OBJ_LIST); // Throws
            construct_from_collection(view, ObjListBox::from_raw(copy).expect("the copy is an object")); // Throws
            let constructed = OnUnwind::new(view, TableView::destroy);
            (*view).do_sync(); // Throws
            with_sort_descriptor_copy(order, |order| (*view).sort(order)); // Throws
            constructed.disarm();
        }
    }
}

export!("_ZNK5realm6LnkLst15get_sorted_viewENS_14SortDescriptorE",
    unsafe fn(result: &mut MaybeUninit<TableView>, this: &LnkLst, order: *const u8) -> *mut TableView {
        // SAFETY: C++ passes a descriptor.
        unsafe { this.sorted_view(result, order) } // Throws
        result.as_mut_ptr()
    }
);
export!("_ZNK5realm6LnkLst15get_sorted_viewENS_6ColKeyEb",
    fn(result: &mut MaybeUninit<TableView>, this: &LnkLst, col: i64, ascending: u32) -> *mut TableView {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let ascending = ascending as u8 != 0;
        // SAFETY: the function gets a descriptor.
        with_sort_descriptor(col, ascending, |order| unsafe { this.sorted_view(result, order) }); // Throws
        result.as_mut_ptr()
    }
);
