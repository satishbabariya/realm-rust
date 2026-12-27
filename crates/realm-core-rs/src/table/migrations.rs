//! `Table::migrate_sets_and_dictionaries` and `Table::migrate_set_orderings`.
//!
//! Both collect the matching column keys into a `std::vector<ColKey>`, then
//! walk every object and run the per-collection migration on a stack
//! `Set<T>` (constructed in place, as the oracle inlines `Obj::get_set<T>`)
//! or on the `Dictionary` that `Obj::get_dictionary` returns.

#![allow(unsafe_op_in_unsafe_fn)]
#![allow(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::raw::*;
use crate::libstdcxx::LocalVec;
use super::*;
use crate::cluster::cluster_d1;
use crate::cluster_tree::{iterator_arrow, iterator_inc};
use crate::link_translator::{cbi_set_d2, cbi_set_set_owner, set_init_at};
use crate::dictionary::d1 as dictionary_d1;
use crate::dictionary::links::migrate as dictionary_migrate;
use crate::obj::collections::get_dictionary as obj_get_dictionary;
use crate::set::{
    binary_migration_resort as set_binary_resort, mixed_migrate as set_mixed_migrate,
    mixed_migration_resort as set_mixed_resort, string_migration_resort as set_string_resort,
};

const ITER_SIZE: usize = L::ClusterTreeIterator_SIZE;
const ITER_LEAF: usize = L::ClusterTreeIterator_m_leaf;
const ITER_KEY: usize = L::ClusterTreeIterator_m_key;
const SET_SIZE: usize = 0xc0;
const DICTIONARY_SIZE: usize = L::Dictionary_SIZE;

const ATTR_DICTIONARY: u32 = 64;
const ATTR_SET: u32 = 128;
const COL_TYPE_STRING: i32 = 2;
const COL_TYPE_BINARY: i32 = 4;
const COL_TYPE_MIXED: i32 = 6;

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZTVN5realm3SetINS_5MixedEEE"]
    static SET_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_10StringDataEEE"]
    static SET_STRING_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm3SetINS_10BinaryDataEEE"]
    static SET_BINARY_VTABLE: [*const u8; 0];
}

/// A local `ClusterTree::Iterator`, its leaf destroyed in place on exit.
struct CtIter([u64; ITER_SIZE / 8]);
impl CtIter {
    fn ptr(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    fn key(&self) -> u64 {
        self.0[ITER_KEY / 8]
    }
}
impl Drop for CtIter {
    fn drop(&mut self) {
        cluster_d1(unsafe { self.ptr().add(ITER_LEAF) })
    }
}

/// A stack `Set<T>`, destroyed in place (also on unwind).
struct StackSet {
    buf: [u64; SET_SIZE / 8],
    vtable: *const [*const u8; 0],
}
impl StackSet {
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for StackSet {
    fn drop(&mut self) {
        unsafe {
            let p = self.ptr();
            // `~Set<T>()`: own vptrs, then `~CollectionBaseImpl<SetBase>()`.
            *fld::<*const u8>(p, 0) = self.vtable.cast::<u8>().add(0x10);
            *fld::<*const u8>(p, 0x10) = self.vtable.cast::<u8>().add(0x168);
            cbi_set_d2(p);
        }
    }
}

/// `auto set = obj.get_set<T>(col); f(set);` (the column checks cannot fail:
/// the callers filtered the keys).
unsafe fn with_set(obj: *const u8, col: i64, vtable: *const [*const u8; 0], f: unsafe extern "C-unwind" fn(*mut u8)) {
    let mut s = StackSet { buf: [0; SET_SIZE / 8], vtable };
    let p = s.ptr();
    set_init_at(p, vtable, col);
    cbi_set_set_owner(p, obj, col);
    f(p);
}

/// A stack `Dictionary`, built in place by `Obj::get_dictionary` (it points
/// into itself, so it is never moved) and destroyed once built.
struct StackDict {
    buf: [u64; DICTIONARY_SIZE / 8],
    built: bool,
}
impl Drop for StackDict {
    fn drop(&mut self) {
        if self.built {
            unsafe { dictionary_d1(self.buf.as_mut_ptr().cast()) }
        }
    }
}

/// The column keys of `t` (`get_column_keys()`) that `keep` accepts.
unsafe fn collect(t: *const u8, keep: impl Fn(i64) -> bool) -> LocalVec<i64> {
    let mut v = LocalVec::<i64>::new();
    let cref = crate::types::TableRef { table: t as *mut u8, version: allocator_get_instance_version(t as *mut u8) };
    let n = public_column_count(crate::table_ref::const_table_ref_arrow(&cref));
    for i in 0..n {
        let tt = crate::table_ref::const_table_ref_arrow(&cref);
        let col = spec_ndx2colkey(tt, i);
        if keep(col) {
            v.push(col);
        }
    }
    v
}

/// `for (auto obj : *this) for (auto col : cols) f(obj, col);`
unsafe fn for_each_obj(t: *const u8, cols: &[i64], f: impl Fn(*const u8, i64)) {
    let mut it = CtIter([0; ITER_SIZE / 8]);
    super::objects::begin(it.ptr(), Table::from_ptr(t));
    let mut end = CtIter([0; ITER_SIZE / 8]);
    super::objects::end(end.ptr(), Table::from_ptr(t));
    while it.key() != end.key() {
        let mut obj = [0u64; L::Obj_SIZE / 8];
        core::ptr::copy_nonoverlapping(iterator_arrow(it.ptr()), obj.as_mut_ptr().cast::<u8>(), L::Obj_SIZE);
        for &col in cols.iter() {
            f(obj.as_ptr().cast(), col);
        }
        iterator_inc(it.ptr());
    }
}

/// `void Table::migrate_sets_and_dictionaries()`
#[export_name = "_ZN5realm5Table29migrate_sets_and_dictionariesEv"]
pub unsafe extern "C-unwind" fn migrate_sets_and_dictionaries(t: *mut u8) {
    let cols = collect(t, |c| col_attrs(c) & ATTR_DICTIONARY != 0 || (col_attrs(c) & ATTR_SET != 0 && col_type(c) == COL_TYPE_MIXED));
    if !cols.is_empty() {
        for_each_obj(t, &cols, |obj, col| {
            if col_attrs(col) & ATTR_SET != 0 {
                with_set(obj, col, &raw const SET_MIXED_VTABLE, set_mixed_migrate);
            } else if col_attrs(col) & ATTR_DICTIONARY != 0 {
                let mut d = StackDict { buf: [0; DICTIONARY_SIZE / 8], built: false };
                let p = d.buf.as_mut_ptr().cast::<u8>();
                obj_get_dictionary(p, obj.cast(), col);
                d.built = true;
                dictionary_migrate(p);
            }
        });
    }
}

/// `void Table::migrate_set_orderings()`
#[export_name = "_ZN5realm5Table21migrate_set_orderingsEv"]
pub unsafe extern "C-unwind" fn migrate_set_orderings(t: *mut u8) {
    let cols = collect(t, |c| {
        col_attrs(c) & ATTR_SET != 0 && matches!(col_type(c), COL_TYPE_MIXED | COL_TYPE_STRING | COL_TYPE_BINARY)
    });
    if !cols.is_empty() {
        for_each_obj(t, &cols, |obj, col| match col_type(col) {
            COL_TYPE_MIXED => with_set(obj, col, &raw const SET_MIXED_VTABLE, set_mixed_resort),
            COL_TYPE_BINARY => with_set(obj, col, &raw const SET_BINARY_VTABLE, set_binary_resort),
            _ => with_set(obj, col, &raw const SET_STRING_VTABLE, set_string_resort),
        });
    }
}
