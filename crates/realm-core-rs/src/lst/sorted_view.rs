//! The `TableView` of a `LnkLst`: `LnkLst::get_sorted_view` and the constructor of a view from an
//! `ObjList`.

use core::mem::MaybeUninit;

use super::lnk_lst::{LnkLst, OBJ_LIST};
use crate::abi::array::vtable_fn;
use crate::abi::layout as L;
use crate::bpt::export;
use crate::cxx::CxxObj;
use crate::libstdcxx::StdVec;
use crate::obj::Obj;
use crate::query::inline::table_view_d1;
use crate::sort_descriptor::{sort_d1 as sort_descriptor_d1, sort_descriptor_copy_c1};
use crate::table::Table;
use crate::table_ref::const_table_ref_bool;
use crate::table_view::{table_view_do_sync, table_view_sort, with_sort_descriptor_col};
use crate::types::TableRef;

/// A `TableView` in place. It is not typed yet.
type View = [u64; L::TableView_SIZE / 8];

/// The version of a table when the view was brought up to date (`std::pair<TableKey, uint64_t>`).
#[repr(C)]
#[derive(Clone, Copy)]
struct SeenVersion {
    table: u32,
    content_version: u64,
}

/// A `unique_ptr<ObjList>`: null, or the `ObjList` base of an object that this owns.
#[repr(transparent)]
struct ObjListPtr(*mut u8);

impl Drop for ObjListPtr {
    fn drop(&mut self) {
        /// The deleting destructor.
        const DELETE_VSLOT: usize = 8;
        if !self.0.is_null() {
            type Delete = unsafe extern "C-unwind" fn(*mut u8);
            // SAFETY: this owns the object. The slot has this signature.
            unsafe { vtable_fn::<Delete>(self.0, DELETE_VSLOT)(self.0) }
        }
    }
}

/// Destroys the view if a later step throws.
struct OnUnwind(*mut u8);
impl Drop for OnUnwind {
    fn drop(&mut self) {
        // SAFETY: the view is constructed.
        unsafe { table_view_d1(self.0) }
    }
}

/// `TableView(source_table, source_column, linked_obj, collection)`: a view that is empty until
/// `do_sync()`. It depends on the version of each table in `tables`.
///
/// # Safety
/// `this` must be writable. The view owns `collection`, which is null or an `ObjList`. The tables
/// must be alive if their refs are not null.
pub(crate) unsafe fn construct_table_view(
    this: *mut u8,
    source_table: TableRef,
    source_column: i64,
    linked_obj: Obj,
    collection: *mut u8,
    tables: &[TableRef],
) {
    extern "C" {
        #[link_name = "_ZTVN5realm9TableViewE"]
        static TABLE_VIEW_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN5realm18DescriptorOrderingE"]
        static DESCRIPTOR_ORDERING_VTABLE: [*const u8; 0];
    }
    // SAFETY: same contract. The offsets are those of the fields. What is zero here is empty, so the
    // view is constructed before the first step that can throw.
    unsafe {
        this.cast::<View>().write([0; L::TableView_SIZE / 8]);
        this.cast::<*const u8>().write((&raw const TABLE_VIEW_VTABLE).cast::<u8>().add(0x10));
        this.add(L::TableView_m_table).cast::<TableRef>().write(source_table);
        this.add(L::TableView_m_source_column_key).cast::<i64>().write(source_column);
        this.add(L::TableView_m_linked_obj).cast::<Obj>().write(linked_obj);
        this.add(L::TableView_m_collection_source).cast::<*mut u8>().write(collection);
        let ordering = (&raw const DESCRIPTOR_ORDERING_VTABLE).cast::<u8>().add(0x10);
        this.add(L::TableView_m_descriptor_ordering).cast::<*const u8>().write(ordering);
        this.add(L::TableView_m_limit).cast::<i64>().write(-1);
        this.add(L::TableView_m_key_values + L::KeyValues_m_attached).write(1);
        let constructed = OnUnwind(this);
        let seen_versions = &mut *this.add(L::TableView_m_last_seen_versions).cast::<StdVec<SeenVersion>>();
        for table in tables {
            let content_version = Table::from_ref(table).content_version(); // Throws
            seen_versions.push(SeenVersion { table: Table::from_ref(table).key(), content_version }); // Throws
        }
        core::mem::forget(constructed);
    }
}

/// `TableView(std::unique_ptr<ObjList>&& collection)`
///
/// # Safety
/// `this` must be writable. The collection must not be null.
unsafe fn construct_from_collection(this: *mut u8, collection: &mut ObjListPtr) {
    /// `get_target_table()` of an `ObjList`
    const GET_TARGET_TABLE_VSLOT: usize = 0x18;
    type GetTargetTable = unsafe extern "C-unwind" fn(*mut u8) -> TableRef;
    // SAFETY: same contract. The slot has this signature.
    unsafe {
        let table = vtable_fn::<GetTargetTable>(collection.0, GET_TARGET_TABLE_VSLOT)(collection.0); // Throws
        let collection = core::mem::replace(&mut collection.0, core::ptr::null_mut());
        let tables = if const_table_ref_bool(&table) { &[table][..] } else { &[][..] };
        construct_table_view(this, table, L::ColKey_null_value, Obj::null(), collection, tables); // Throws
    }
}

export!("_ZN5realm9TableViewC1EOSt10unique_ptrINS_7ObjListESt14default_deleteIS2_EE",
    unsafe fn(this: *mut u8, collection: &mut ObjListPtr) -> *mut u8 {
        // SAFETY: C++ passes memory for a view.
        unsafe { construct_from_collection(this, collection) } // Throws
        this
    }
);

impl LnkLst {
    /// `get_sorted_view(order)`
    ///
    /// # Safety
    /// `order` must point to a `SortDescriptor`.
    unsafe fn sorted_view(&self, result: &mut MaybeUninit<View>, order: *const u8) {
        let view = result.as_mut_ptr().cast::<u8>();
        self.update_if_needed(); // Throws
        // SAFETY: same contract. The view stays in place.
        unsafe {
            {
                let mut copy = ObjListPtr(self.clone_unique().cast::<u8>().add(OBJ_LIST)); // Throws
                construct_from_collection(view, &mut copy); // Throws
            }
            let constructed = OnUnwind(view);
            table_view_do_sync(view); // Throws
            let mut order_copy = CxxObj::<{ L::SortDescriptor_SIZE / 8 }>::new();
            sort_descriptor_copy_c1(order_copy.ptr(), order); // Throws
            order_copy.constructed(|order| sort_descriptor_d1(order));
            table_view_sort(view, order_copy.ptr()); // Throws
            order_copy.destroy();
            core::mem::forget(constructed);
        }
    }
}

export!("_ZNK5realm6LnkLst15get_sorted_viewENS_14SortDescriptorE",
    unsafe fn(result: &mut MaybeUninit<View>, this: &LnkLst, order: *const u8) -> *mut View {
        // SAFETY: C++ passes a descriptor.
        unsafe { this.sorted_view(result, order) } // Throws
        result.as_mut_ptr()
    }
);
export!("_ZNK5realm6LnkLst15get_sorted_viewENS_6ColKeyEb",
    fn(result: &mut MaybeUninit<View>, this: &LnkLst, col: i64, ascending: u32) -> *mut View {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let ascending = ascending as u8 != 0;
        // SAFETY: the function gets a descriptor.
        unsafe { with_sort_descriptor_col(col, ascending, |order| this.sorted_view(result, order)) } // Throws
        result.as_mut_ptr()
    }
);
