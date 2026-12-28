//! Helpers over raw pointers, for the modules that do not use the methods of [`Obj`] and [`Table`]
//! yet. New code should not use them.

#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;

#[inline]
pub(crate) unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

/// `Allocator::get_storage_version()`
#[inline]
pub(crate) unsafe fn storage_version(alloc: *const u8) -> u64 {
    (*fld::<AtomicU64>(alloc, L::Allocator_m_storage_versioning_counter)).load(Ordering::Acquire)
}
#[inline]
pub(crate) unsafe fn table_key(t: *const u8) -> u32 {
    *fld::<u32>(t, L::Table_m_key)
}
#[inline]
pub(crate) unsafe fn table_is_embedded(t: *const u8) -> bool {
    *fld::<u8>(t, L::Table_m_table_type) == L::Table_Type_Embedded
}
/// `m_leaf_ndx2spec_ndx[idx]`
#[inline]
pub(crate) unsafe fn leaf_ndx2spec_ndx(t: *const u8, idx: u32) -> usize {
    let v = *fld::<*const usize>(t, L::Table_m_leaf_ndx2spec_ndx);
    *v.add(idx as usize)
}
/// `Table::get_column_name(ColKey)` (inline).
pub(crate) unsafe fn table_column_name(t: *const u8, col: i64) -> StringData {
    let spec_ndx = leaf_ndx2spec_ndx(t, col_idx(col));
    crate::array_string_short::get(t.add(L::Table_m_spec + L::Spec_m_names), spec_ndx)
}
/// `Group::table_name_to_class_name(name)`: strip a leading `"class_"`.
pub(crate) unsafe fn table_name_to_class_name(name: StringData) -> StringData {
    const PREFIX: &[u8] = b"class_";
    if name.size >= PREFIX.len() && core::slice::from_raw_parts(name.data, PREFIX.len()) == PREFIX {
        return StringData { data: name.data.add(PREFIX.len()), size: name.size - PREFIX.len() };
    }
    name
}
/// `Table::for_each_backlink_column(f)` (inline): over `m_leaf_ndx2colkey`,
/// skipping null keys and non-backlink columns, until `f` says stop (true).
/// Returns true if stopped.
pub(crate) unsafe fn for_each_backlink_column(t: *const u8, mut f: impl FnMut(i64) -> bool) -> bool {
    let v = fld::<[*const i64; 3]>(t, L::Table_m_leaf_ndx2colkey);
    let (mut p, end) = ((*v)[0], (*v)[1]);
    while p != end {
        let ck = *p;
        p = p.add(1);
        if ck == COL_NULL || col_type(ck) != CT_BACKLINK {
            continue;
        }
        if f(ck) {
            return true;
        }
    }
    false
}

/// `Table::get_object(key)`: `m_clusters.get(key)`.
pub(crate) unsafe fn table_get_object(t: *const u8, key: i64) -> Obj {
    Table::from_ptr(t).clusters.get(key)
}
/// `ClusterTree::try_get_obj(ObjKey)` (inline).
pub(crate) unsafe fn tree_try_get_obj(tree: *const u8, key: i64) -> Obj {
    (*tree.cast::<ClusterTree>()).find(key).unwrap_or(Obj::null())
}

/// `m_table->` (the checked `TableRef::operator->`).
#[inline]
pub(crate) unsafe fn tarrow(o: *const Obj) -> *mut u8 {
    tref_arrow((&raw const (*o).table).cast())
}
/// `get_table()->` on a copy of `m_table`.
#[inline]
pub(crate) unsafe fn get_table_arrow(o: *const Obj) -> *mut u8 {
    let t = (*o).table.get();
    tref_arrow((&raw const t).cast())
}

/// `Obj::_update_if_needed()` (inline)
#[inline]
pub(crate) unsafe fn _update_if_needed(o: *const Obj) -> bool {
    if storage_version((*o).table.get().table) != (*o).storage_version.get() {
        return (*o).update();
    }
    false
}

/// `_get<Mixed>(ColKey::Idx)`
pub(crate) unsafe fn mixed_at(o: *const Obj, idx: u32) -> Mixed {
    (*o).mixed_field(idx)
}

