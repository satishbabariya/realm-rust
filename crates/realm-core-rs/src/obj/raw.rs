//! Helpers over raw pointers, for the modules that do not use the methods of [`Obj`] and [`Table`]
//! yet. New code should not use them.

#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::*;
use crate::abi::array::ArrayPtr;

#[inline]
pub(crate) unsafe fn fld<T>(base: *const u8, off: usize) -> *mut T {
    base.add(off) as *mut T
}

/// `Allocator::get_storage_version()`
#[inline]
pub(crate) unsafe fn storage_version(alloc: *const u8) -> u64 {
    (*fld::<AtomicU64>(alloc, L::Allocator_m_storage_versioning_counter)).load(Ordering::Acquire)
}
/// `Allocator::bump_content_version()`
#[inline]
pub(crate) unsafe fn bump_content_version(alloc: *const u8) {
    (*fld::<AtomicU64>(alloc, L::Allocator_m_content_versioning_counter)).fetch_add(1, Ordering::AcqRel);
}

#[inline]
pub(crate) unsafe fn table_key(t: *const u8) -> u32 {
    *fld::<u32>(t, L::Table_m_key)
}
#[inline]
pub(crate) unsafe fn table_is_embedded(t: *const u8) -> bool {
    *fld::<u8>(t, L::Table_m_table_type) == L::Table_Type_Embedded
}
#[inline]
pub(crate) unsafe fn table_is_asymmetric(t: *const u8) -> bool {
    *fld::<u8>(t, L::Table_m_table_type) == 2
}
/// `table->m_tombstones.get()`
#[inline]
pub(crate) unsafe fn table_tombstones(t: *const u8) -> *mut u8 {
    *fld::<*mut u8>(t, L::Table_m_tombstones)
}
#[inline]
pub(crate) unsafe fn table_clusters(t: *const u8) -> *mut u8 {
    t.add(L::Table_m_clusters) as *mut u8
}
#[inline]
pub(crate) unsafe fn table_spec(t: *const u8) -> *mut u8 {
    t.add(L::Table_m_spec) as *mut u8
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

/// `m_table.unchecked_ptr()`
#[inline]
pub(crate) unsafe fn tp(o: *const Obj) -> *mut u8 {
    (*o).table.get().table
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
    if storage_version(tp(o)) != (*o).storage_version.get() {
        return (*o).update();
    }
    false
}


/// `get_unfiltered_mixed(ColKey::Idx)`
pub(crate) unsafe fn unfiltered_mixed(o: *const Obj, idx: u32) -> Mixed {
    (*o).table();
    (*o).current_field(idx)
}


/// `_get<Mixed>(ColKey::Idx)`
pub(crate) unsafe fn mixed_at(o: *const Obj, idx: u32) -> Mixed {
    (*o).mixed_field(idx)
}


/// `get_any(ColKey)`
pub(crate) unsafe fn any_at(o: *const Obj, col: i64) -> Mixed {
    (*o).value(col)
}


/// The `Array fallback(alloc); Array& fields = get_tree_top()->get_fields_accessor(
/// fallback, m_mem);` pair every setter opens with.
pub(crate) struct Fields {
    fallback: crate::abi::array::StackArray,
    pub(crate) fields: *mut u8,
}
impl Fields {
    /// Build `fallback` in place (`self` must not move afterwards).
    pub(crate) unsafe fn new(alloc: *const u8) -> Fields {
        Fields { fallback: crate::abi::array::stack_array(alloc), fields: core::ptr::null_mut() }
    }
    pub(crate) unsafe fn get(&mut self, o: *const Obj) -> *mut u8 {
        self.fields = (*o).tree().fields_accessor(self.fallback.ptr(), (*o).mem.get());
        self.fields
    }
}

/// `Obj::sync(Node& arr)` (force-inlined)
pub(crate) unsafe fn sync(o: *mut Obj, arr: *mut u8) {
    let a = ArrayPtr(arr);
    let r = a.r#ref();
    if *fld::<bool>(arr, L::Array_m_missing_parent_update) {
        (*o).tree().update_ref_in_parent((*o).key, r);
    }
    if (*o).mem.get().r#ref != r {
        (*o).mem.set(a.get_mem());
        (*o).storage_version.set(storage_version(a.alloc_ptr()));
    }
}

/// `SearchIndex::set(ObjKey, const Mixed&)` (vslot 0x18)
pub(crate) unsafe fn index_set(index: *mut u8, key: i64, value: &Mixed) {
    let f: unsafe extern "C-unwind" fn(*mut u8, i64, *const Mixed) = core::mem::transmute(*(*(index as *const *const usize)).add(0x18 / 8));
    f(index, key, value)
}

/// `Replication::set(const Table*, ColKey, ObjKey, Mixed, _impl::Instruction)`
/// (vslot 0x50); `instr_Set` 13, `instr_SetDefault` 14.
pub(crate) unsafe fn repl_set(repl: *mut u8, t: *const u8, col: i64, key: i64, value: Mixed, is_default: bool) {
    let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, i64, i64, Mixed, i32) =
        core::mem::transmute(*(*(repl as *const *const usize)).add(0x50 / 8));
    f(repl, t, col, key, value, 13 + is_default as i32)
}

/// `throw NotNullable(class_name, column_name)`
pub(crate) unsafe fn throw_not_nullable(o: *const Obj, col: i64) -> ! {
    (*o).throw_not_nullable(col)
}
