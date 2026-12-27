//! Access to a table by offsets, for the files of this module that do not use [`Table`] yet.

#![allow(dead_code)]
#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::sync::atomic::{AtomicU64, Ordering};

use super::{col_index, Table, COLKEY_NULL};
pub(super) use crate::abi::array::ArrayPtr;
use crate::array_string_short::StringData;
pub(super) use crate::node::array_payload_d2;
pub(super) use crate::query::inline::table_check_column as check_column;
use crate::abi::layout as L;
use crate::libstdcxx::StdVec;

pub(crate) const TOP: usize = 0x48;
pub(crate) const SPEC: usize = 0xb8;
pub(crate) const CLUSTERS: usize = 0x360;
pub(crate) const TOMBSTONES: usize = 0x390;
pub(crate) const KEY: usize = 0x398;
pub(crate) const INDEX_REFS: usize = 0x3a0;
pub(crate) const OPPOSITE_TABLE: usize = 0x410;
pub(crate) const OPPOSITE_COLUMN: usize = 0x480;
pub(crate) const INDEX_ACCESSORS: usize = 0x4f0;
pub(crate) const PRIMARY_KEY_COL: usize = 0x508;
pub(crate) const REPL: usize = 0x510;
pub(crate) const IS_FROZEN: usize = 0x518;
pub(crate) const HAS_ANY_EMBEDDED: usize = 0x519;
pub(crate) const OWN_REF: usize = 0x520;
pub(crate) const LEAF_NDX2COLKEY: usize = 0x530;
pub(crate) const SPEC_NDX2LEAF_NDX: usize = 0x548;
pub(crate) const LEAF_NDX2SPEC_NDX: usize = 0x560;
pub(crate) const TABLE_TYPE: usize = 0x578;
pub(crate) const IN_FILE_VERSION: usize = 0x580;
pub(crate) const COOKIE: usize = 0x588;

pub(crate) const SPEC_TOP: usize = SPEC;
pub(crate) const SPEC_TYPES: usize = SPEC + 0x70;
pub(crate) const SPEC_NAMES: usize = SPEC + 0xe0;
pub(crate) const SPEC_ATTR: usize = SPEC + 0x150;
pub(crate) const SPEC_ENUMKEYS: usize = SPEC + 0x1c0;
pub(crate) const SPEC_KEYS: usize = SPEC + 0x230;
pub(crate) const SPEC_NUM_PUBLIC_COLUMNS: usize = SPEC + 0x2a0;

#[inline]
pub(crate) unsafe fn fld<T>(t: *const u8, off: usize) -> *mut T {
    t.add(off) as *mut T
}
#[inline]
pub(crate) unsafe fn rd<T: Copy>(t: *const u8, off: usize) -> T {
    *fld::<T>(t, off)
}
#[inline]
pub(crate) unsafe fn wr<T>(t: *const u8, off: usize, v: T) {
    *fld::<T>(t, off) = v
}
#[inline]
pub(crate) unsafe fn arr(t: *const u8, off: usize) -> ArrayPtr {
    ArrayPtr(t.add(off) as *mut u8)
}
#[inline]
pub(crate) unsafe fn vfn(obj: *const u8, slot: usize) -> *const u8 {
    *((*(obj as *const *const u8)).add(slot) as *const *const u8)
}

/// `Replication* Table::get_repl() const`: `*m_repl`.
#[inline]
pub(crate) unsafe fn get_repl(t: *const u8) -> *mut u8 {
    *rd::<*const *mut u8>(t, REPL)
}
#[inline]
pub(crate) unsafe fn key(t: *const u8) -> u32 {
    rd(t, KEY)
}
#[inline]
pub(crate) unsafe fn bump_content_version(t: *const u8) {
    (*fld::<AtomicU64>(t, L::Allocator_m_content_versioning_counter)).fetch_add(1, Ordering::AcqRel);
}
#[inline]
pub(crate) unsafe fn bump_storage_version(t: *const u8) {
    (*fld::<AtomicU64>(t, L::Allocator_m_storage_versioning_counter)).fetch_add(1, Ordering::AcqRel);
}

#[inline]
pub(crate) unsafe fn vec<T>(t: *const u8, off: usize) -> *mut StdVec<T> {
    fld::<StdVec<T>>(t, off)
}

/// `ColKey Table::leaf_ndx2colkey(ColKey::Idx) const`
#[inline]
pub(crate) unsafe fn leaf_ndx2colkey(t: *const u8, idx: usize) -> i64 {
    let v = &*vec::<i64>(t, LEAF_NDX2COLKEY);
    v.as_slice().get(idx).copied().unwrap_or(COLKEY_NULL)
}
/// `size_t Table::leaf_ndx2spec_ndx(ColKey::Idx) const`
#[inline]
pub(crate) unsafe fn leaf_ndx2spec_ndx(t: *const u8, idx: usize) -> usize {
    (*vec::<usize>(t, LEAF_NDX2SPEC_NDX)).as_slice()[idx]
}
/// `size_t Table::colkey2spec_ndx(ColKey) const`
#[inline]
pub(crate) unsafe fn colkey2spec_ndx(t: *const u8, ck: i64) -> usize {
    leaf_ndx2spec_ndx(t, col_index(ck))
}
/// `ColKey Table::spec_ndx2colkey(size_t) const`
#[inline]
pub(crate) unsafe fn spec_ndx2colkey(t: *const u8, spec_ndx: usize) -> i64 {
    let leaf = (*vec::<u32>(t, SPEC_NDX2LEAF_NDX)).as_slice()[spec_ndx];
    leaf_ndx2colkey(t, leaf as usize)
}
/// `Spec::get_public_column_count()`
#[inline]
pub(crate) unsafe fn public_column_count(t: *const u8) -> usize {
    rd(t, SPEC_NUM_PUBLIC_COLUMNS)
}
/// `Spec::get_column_count()`: the size of the types array.
#[inline]
pub(crate) unsafe fn spec_column_count(t: *const u8) -> usize {
    arr(t, SPEC_TYPES).size()
}
/// `Table::get_column_attr(ColKey)`: the spec's attribute word.
pub(crate) unsafe fn spec_column_attr(t: *const u8, spec_ndx: usize) -> u32 {
    arr(t, SPEC_ATTR).get(spec_ndx) as u32
}


/// A virtual member function pointer at `slot` bytes past the vptr.
#[inline]
pub(crate) unsafe fn vslot<F: Copy>(obj: *const u8, slot: usize) -> F {
    crate::abi::array::vtable_fn(obj, slot)
}

/// `cluster->node_size()`
pub(super) const VS_NODE_SIZE: usize = 0x48;

/// [`Table::from_ptr`]
#[inline]
pub(super) unsafe fn table<'a>(t: *const u8) -> &'a Table {
    Table::from_ptr(t)
}

/// `StringData Table::get_column_name(ColKey) const`
pub(super) unsafe fn get_column_name(t: *const u8, col_key: i64) -> StringData {
    table(t).column_name(col_key)
}

/// `Mixed(value)`, from the words of the value.
pub(super) fn mixed_of(data_type: i32, w0: u64, w1: u64) -> crate::types::Mixed {
    crate::types::Mixed::new(data_type, [w0, w1])
}

/// The virtual deleting destructor of an object with a vtable.
///
/// # Safety
/// `p` must be such an object on the heap that is not used again.
pub(super) unsafe fn virtual_d0(p: *mut u8) {
    // SAFETY: same contract. Slot 1 is the deleting destructor.
    unsafe { crate::abi::array::vtable_fn::<unsafe extern "C-unwind" fn(*mut u8)>(p, 8)(p) }
}
