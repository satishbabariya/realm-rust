//! `realm::converters` (object_converter.cpp): copying an object's values
//! into another object, in the same Realm or another one, with the fewest
//! writes. `Obj::handle_multiple_backlinks_during_schema_migration` drives it
//! through `EmbeddedObjectConverter::track` / `process_pending`; the client
//! reset code (sync, not built here) calls the rest.
//!
//! The order of the calls is that of the C++ object code, also where C++
//! leaves it open: of two arguments, the second is evaluated first. The
//! vectors allocate as in C++.
//!
//! Collections in a `Mixed` are in `object_converter/nested.rs`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod nested;

use core::cell::Cell;
use core::mem::{offset_of, size_of};

use nested::{handle_dictionary_in_mixed, handle_list_in_mixed};

use crate::abi::layout as L;
use crate::collection::base::CollectionType;
use crate::dictionary::Dictionary;
use crate::libstdcxx::{LocalVec, Movable, StdVec};
use crate::lst::mixed::LstMixed;
use crate::lst::ListBase;
use crate::obj::{mixed_key, Obj, NULL_KEY};
use crate::set::SetBase;
use crate::table::columns::get_opposite_table;
use crate::table::objects::{create_object, get_name, get_object_with_primary_key, get_primary_key};
use crate::table::{
    col_attrs, col_type, Table, ATTR_DICTIONARY, ATTR_LIST, ATTR_SET, COLKEY_NULL, COL_TYPE_MIXED,
};
use crate::table_ref::const_table_ref_bool;
use crate::types::{data_type, Mixed, ObjLink, TableRef};

const OBJECT_CONVERTER_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object_converter.cpp\0");

/// Compares two values of live objects.
fn compare(a: &Mixed, b: &Mixed) -> i32 {
    // SAFETY: the strings and binaries of the values here are in live objects.
    unsafe { crate::mixed::compare(a, b) }
}

/// Makes a new object in a table without a primary key.
fn new_object(table: &Table) -> Obj {
    create_object(table, NULL_KEY, &StdVec::EMPTY) // Throws
}

// ---------------------------------------------------------------------------
// EmbeddedObjectConverter

/// `EmbeddedObjectConverter::EmbeddedToCheck`
#[repr(C)]
struct EmbeddedToCheck {
    embedded_in_src: Obj,
    embedded_in_dst: Obj,
}
// SAFETY: an object does not point into itself.
unsafe impl Movable for EmbeddedToCheck {}
const _: () = assert!(size_of::<EmbeddedToCheck>() == L::EmbeddedToCheck_SIZE);
const _: () = assert!(offset_of!(EmbeddedToCheck, embedded_in_dst) == L::EmbeddedToCheck_embedded_in_dst);

/// `EmbeddedObjectConverter`: the embedded objects that still need a copy. A copy can add more.
#[repr(C)]
pub struct EmbeddedObjectConverter {
    pending: Cell<LocalVec<EmbeddedToCheck>>,
}
const _: () = assert!(size_of::<EmbeddedObjectConverter>() == L::EmbeddedObjectConverter_SIZE);

impl EmbeddedObjectConverter {
    pub(crate) const fn new() -> Self {
        EmbeddedObjectConverter { pending: Cell::new(LocalVec::new()) }
    }

    /// Runs `f` with the vector. `f` must not use this converter.
    fn with_pending<R>(&self, f: impl FnOnce(&mut LocalVec<EmbeddedToCheck>) -> R) -> R {
        let mut pending = self.pending.replace(LocalVec::new());
        let result = f(&mut pending); // Throws
        self.pending.set(pending);
        result
    }

    /// `track(src, dst)`: `dst` must become a copy of `src`.
    pub(crate) fn track(&self, src: &Obj, dst: &Obj) {
        let entry = EmbeddedToCheck { embedded_in_src: src.clone(), embedded_in_dst: dst.clone() };
        self.with_pending(|pending| pending.push(entry)); // Throws
    }

    /// `process_pending()`: copies the objects of the calls of [`track`](Self::track).
    pub(crate) fn process_pending(&self) {
        let mut converters = ConverterMap(LocalVec::new());
        while let Some(EmbeddedToCheck { embedded_in_src, embedded_in_dst }) = self.with_pending(LocalVec::pop) {
            let (src_table, dst_table) = (embedded_in_src.table_ref(), embedded_in_dst.table_ref());
            let key = embedded_in_dst.table().key(); // Throws
            // Throws
            let converter = converters.get_or_insert(key, || {
                // SAFETY: the tables are those of live objects.
                unsafe { ObjectConverter::new(src_table, dst_table, Some(self)) }
            });
            converter.copy(&embedded_in_src, &embedded_in_dst, None); // Throws
        }
    }
}

/// `std::pair<TableKey, InterRealmObjectConverter>`
#[repr(C)]
struct ConverterPair<'a> {
    key: u32,
    converter: ObjectConverter<'a>,
}
// SAFETY: a converter has pointers only to its buffer.
unsafe impl Movable for ConverterPair<'_> {}
const _: () = assert!(size_of::<ConverterPair<'_>>() == L::ConverterPair_SIZE);
const _: () = assert!(offset_of!(ConverterPair<'_>, converter) == L::ConverterPair_second);

/// `util::FlatMap<TableKey, InterRealmObjectConverter>`: a vector in the order of the keys.
struct ConverterMap<'a>(LocalVec<ConverterPair<'a>>);

impl<'a> ConverterMap<'a> {
    fn get_or_insert(&mut self, key: u32, make: impl FnOnce() -> ObjectConverter<'a>) -> &ObjectConverter<'a> {
        let ndx = match self.0.binary_search_by_key(&key, |pair| pair.key) {
            Ok(ndx) => ndx,
            Err(ndx) => {
                self.0 .0.insert(ndx, ConverterPair { key, converter: make() }); // Throws
                ndx
            }
        };
        &self.0[ndx].converter
    }
}

impl Drop for ConverterMap<'_> {
    fn drop(&mut self) {
        // SAFETY: the vector owns its elements, and only frees its buffer after this.
        unsafe { core::ptr::from_mut(&mut self.0[..]).drop_in_place() }
    }
}

/// `void EmbeddedObjectConverter::track(const Obj&, const Obj&)`
#[export_name = "_ZN5realm10converters23EmbeddedObjectConverter5trackERKNS_3ObjES4_"]
pub extern "C-unwind" fn track(this: &EmbeddedObjectConverter, src: &Obj, dst: &Obj) {
    this.track(src, dst) // Throws
}

/// `void EmbeddedObjectConverter::process_pending()`
#[export_name = "_ZN5realm10converters23EmbeddedObjectConverter15process_pendingEv"]
pub extern "C-unwind" fn process_pending(this: &EmbeddedObjectConverter) {
    this.process_pending() // Throws
}

/// `std::vector<size_t>::push_back`, which object_converter.cpp.o is the first to define.
#[export_name = "_ZNSt6vectorImSaImEE9push_backERKm"]
pub extern "C-unwind" fn vector_size_t_push_back(vector: &mut StdVec<usize>, value: &usize) {
    vector.push(*value) // Throws
}

// ---------------------------------------------------------------------------
// InterRealmValueConverter

/// `InterRealmValueConverter::ConversionResult`
#[repr(C)]
pub struct ConversionResult {
    converted_value: Mixed,
    /// The value is a link to `src_embedded_to_check`, which needs a new object in the destination.
    requires_new_embedded_object: bool,
    src_embedded_to_check: Obj,
}
const _: () = {
    type T = ConversionResult;
    assert!(size_of::<T>() == L::ConversionResult_SIZE);
    assert!(offset_of!(T, converted_value) == L::ConversionResult_converted_value);
    assert!(offset_of!(T, requires_new_embedded_object) == L::ConversionResult_requires_new_embedded_object);
    assert!(offset_of!(T, src_embedded_to_check) == L::ConversionResult_src_embedded_to_check);
};

/// `InterRealmValueConverter`: copies the values of one column to a column of another table. The
/// tables are alive, or their groups still have the accessors.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ValueConverter<'a> {
    dst_link_table: TableRef,
    src_table: TableRef,
    dst_table: TableRef,
    src_col: i64,
    dst_col: i64,
    /// The tables that the links in the columns are to. Null if there are none.
    opposite_of_src: TableRef,
    opposite_of_dst: TableRef,
    embedded_converter: Option<&'a EmbeddedObjectConverter>,
    is_embedded_link: bool,
    primitive_types_only: bool,
}
const _: () = {
    type T = ValueConverter<'static>;
    assert!(size_of::<T>() == L::IRVC_SIZE);
    assert!(offset_of!(T, dst_link_table) == L::IRVC_m_dst_link_table);
    assert!(offset_of!(T, src_table) == L::IRVC_m_src_table);
    assert!(offset_of!(T, dst_table) == L::IRVC_m_dst_table);
    assert!(offset_of!(T, src_col) == L::IRVC_m_src_col);
    assert!(offset_of!(T, dst_col) == L::IRVC_m_dst_col);
    assert!(offset_of!(T, opposite_of_src) == L::IRVC_m_opposite_of_src);
    assert!(offset_of!(T, opposite_of_dst) == L::IRVC_m_opposite_of_dst);
    assert!(offset_of!(T, embedded_converter) == L::IRVC_m_embedded_converter);
    assert!(offset_of!(T, is_embedded_link) == L::IRVC_m_is_embedded_link);
    assert!(offset_of!(T, primitive_types_only) == L::IRVC_m_primitive_types_only);
};

impl<'a> ValueConverter<'a> {
    /// # Safety
    /// The tables must be null, or accessors that their groups have for as long as this is used.
    unsafe fn new(
        src_table: TableRef,
        src_col: i64,
        dst_table: TableRef,
        dst_col: i64,
        embedded_converter: Option<&'a EmbeddedObjectConverter>,
    ) -> Self {
        let has_links = matches!(col_type(src_col), COL_TYPE_MIXED | data_type::LINK | data_type::TYPED_LINK);
        let mut converter = ValueConverter {
            dst_link_table: TableRef::NULL,
            src_table,
            dst_table,
            src_col,
            dst_col,
            opposite_of_src: TableRef::NULL,
            opposite_of_dst: TableRef::NULL,
            embedded_converter,
            is_embedded_link: false,
            primitive_types_only: !has_links,
        };
        if has_links {
            converter.opposite_of_src = get_opposite_table(converter.src_table(), src_col); // Throws
            converter.opposite_of_dst = get_opposite_table(converter.dst_table(), dst_col); // Throws
            converter.is_embedded_link = converter.src_link_table().is_some_and(Table::is_embedded);
        }
        converter
    }

    /// Throws if the table is detached.
    fn src_table(&self) -> &Table {
        // SAFETY: the type's invariant.
        unsafe { Table::from_ref(&self.src_table) } // Throws
    }

    /// Throws if the table is detached.
    fn dst_table(&self) -> &Table {
        // SAFETY: the type's invariant.
        unsafe { Table::from_ref(&self.dst_table) } // Throws
    }

    /// `m_opposite_of_src`, if it is a table that is not detached.
    fn src_link_table(&self) -> Option<&Table> {
        // SAFETY: the type's invariant.
        unsafe { const_table_ref_bool(&self.opposite_of_src).then(|| Table::from_ref(&self.opposite_of_src)) }
    }

    /// `*m_opposite_of_dst`. Throws if there is no table.
    fn dst_link_table(&self) -> &Table {
        // SAFETY: the type's invariant.
        unsafe { Table::from_ref(&self.opposite_of_dst) } // Throws
    }

    fn track(&self, src: &Obj, dst: &Obj) {
        self.embedded_converter.expect("there are links to embedded objects").track(src, dst) // Throws
    }

    /// Compares `src`, as the destination would have it, with `dst`. An embedded object is equal to
    /// any other, because it gets a copy of its own.
    fn cmp(&self, src: Mixed, dst: Mixed, update: Option<&mut bool>) -> i32 {
        self.convert_and_cmp(src, dst, None, update) // Throws
    }

    /// Converts `src`, for a place without a value.
    fn convert(&self, src: Mixed, update: Option<&mut bool>) -> ConversionResult {
        self.convert_for(src, Mixed::NULL, update).1 // Throws
    }

    /// Converts `src`, for the place of `dst`. The first result is that of [`cmp`](Self::cmp).
    fn convert_for(&self, src: Mixed, dst: Mixed, update: Option<&mut bool>) -> (i32, ConversionResult) {
        let mut result = ConversionResult {
            converted_value: Mixed::NULL,
            requires_new_embedded_object: false,
            src_embedded_to_check: Obj::null(),
        };
        let cmp = self.convert_and_cmp(src, dst, Some(&mut result), update); // Throws
        (cmp, result)
    }

    /// `cmp_src_to_dst(src, dst, converted_src_out, did_update_out)`
    fn convert_and_cmp(
        &self,
        src: Mixed,
        dst: Mixed,
        mut converted: Option<&mut ConversionResult>,
        did_update: Option<&mut bool>,
    ) -> i32 {
        let mut converted_src = Mixed::NULL;
        let cmp;
        if self.primitive_types_only || !src.is_link() {
            converted_src = src;
            cmp = compare(&src, &dst);
        } else if let Some(src_link_table) = self.src_link_table() {
            if self.is_embedded_link {
                let src_embedded = src_link_table.clusters.get(src.int_val()); // Throws
                if dst.is_link() {
                    // No need to set the link: there is an embedded object here.
                    let dst_embedded = self.dst_link_table().clusters.get(dst.int_val()); // Throws
                    self.track(&src_embedded, &dst_embedded); // Throws
                    if let Some(converted) = converted {
                        converted.converted_value = mixed_key(dst_embedded.key);
                    }
                    return 0;
                }
                cmp = compare(&src, &dst);
                if let Some(converted) = converted.as_deref_mut() {
                    converted.requires_new_embedded_object = true;
                    converted.src_embedded_to_check = src_embedded;
                }
            } else {
                converted_src = mixed_key(self.convert_link(src_link_table, src.int_val())); // Throws
                let dst = if dst.is_type(data_type::TYPED_LINK) { mixed_key(dst.int_val()) } else { dst };
                cmp = compare(&converted_src, &dst);
            }
        } else {
            // An unresolved link is not transferred.
            if src.int_val() >= NULL_KEY {
                converted_src = self.convert_typed_link(src.link()).into(); // Throws
            }
            cmp = compare(&converted_src, &dst);
        }
        if let Some(converted) = converted {
            converted.converted_value = converted_src;
        }
        if let Some(did_update) = did_update.filter(|_| cmp != 0) {
            *did_update = true;
        }
        cmp
    }

    /// The object of the destination for the object `key` of the source.
    fn convert_link(&self, src_link_table: &Table, key: i64) -> i64 {
        let dst_link_table = self.dst_link_table(); // Throws
        // Throws
        if self.opposite_of_dst == self.opposite_of_src {
            // The same Realm: the key is the same, if there is such an object.
            dst_link_table.clusters.get(key).key
        } else if src_link_table.primary_key_col() != COLKEY_NULL {
            get_object_with_primary_key(dst_link_table, get_primary_key(src_link_table, key)).key
        } else {
            new_object(dst_link_table).key
        }
    }

    /// As [`convert_link`](Self::convert_link), for a link of a `Mixed`.
    fn convert_typed_link(&self, link: ObjLink) -> ObjLink {
        // Throws
        let src_group = self.src_table().parent_group().expect("the table has a group");
        let src_link_ref = src_group.table_ref(link.table);
        let dst_group = self.dst_table().parent_group().expect("the table has a group");
        // SAFETY: the groups have the tables.
        let src_link_table = unsafe { Table::from_ref(&src_link_ref) };
        let dst_link_ref = dst_group.table_ref_by_name(get_name(src_link_table));
        // SAFETY: as above. The group may have no such table: that throws.
        let dst_link_table = || unsafe { Table::from_ref(&dst_link_ref) };
        let dst_link = if src_link_table.primary_key_col() != COLKEY_NULL {
            let primary_key = get_primary_key(src_link_table, link.key);
            let dst_link = get_object_with_primary_key(dst_link_table(), primary_key);
            if !dst_link.truthy() {
                return ObjLink::NULL;
            }
            dst_link
        } else if src_link_ref == dst_link_ref {
            dst_link_table().clusters.get(link.key)
        } else {
            new_object(dst_link_table())
        };
        ObjLink::new(dst_link.key, dst_link_table().key())
    }

    /// `copy_list(src, dst, update_out)`: makes `dst` equal `src`, rewriting only
    /// the middle section between the common prefix and suffix.
    fn copy_list(&self, src: &ListBase, dst: &ListBase, mut update_out: Option<&mut bool>) {
        let (src_values, dst_values) = (src.collection(), dst.collection());
        let len_src = src_values.len(); // Throws
        let len_dst_orig = dst_values.len(); // Throws
        let len_min = len_src.min(len_dst_orig);
        let mut is_equal = |src_ndx: usize, dst_ndx: usize| {
            let dst_value = dst_values.get_any(dst_ndx); // Throws
            let src_value = src_values.get_any(src_ndx); // Throws
            self.cmp(src_value, dst_value, update_out.as_deref_mut()) == 0 // Throws
        };

        let mut ndx = 0;
        while ndx < len_min && is_equal(ndx, ndx) {
            ndx += 1;
        }
        if ndx == len_src && len_src == len_dst_orig {
            // All equal: early out.
            if let Some(update_out) = update_out {
                *update_out = false;
            }
            return;
        }
        let mut suffix_len = 0;
        while suffix_len < len_min - ndx && is_equal(len_src - 1 - suffix_len, len_dst_orig - 1 - suffix_len) {
            suffix_len += 1;
        }

        let mut updated = false;
        let dst_as_link_list = dst_values.as_link_list();
        let link_list = || dst_as_link_list.expect("only a list of links has embedded objects");
        let is_link_to_deleted_object = |value: &Mixed| dst_as_link_list.is_some() && value.is_null();

        let mut dst_to_erase = LocalVec::<usize>::new();
        for ndx in ndx..len_min - suffix_len {
            let src_value = src_values.get_any(ndx); // Throws
            let dst_value = dst_values.get_any(ndx); // Throws
            let (cmp, converted) = self.convert_for(src_value, dst_value, update_out.as_deref_mut()); // Throws
            if cmp == 0 {
                continue;
            }
            // Throws
            if converted.requires_new_embedded_object {
                self.track(&converted.src_embedded_to_check, &link_list().create_and_set(ndx));
            } else if is_link_to_deleted_object(&converted.converted_value) {
                // Lists cannot hold a null link: erase it afterwards.
                dst_to_erase.push(ndx);
            } else {
                // SAFETY: the data of the value is in the source.
                unsafe { dst.set_any(ndx, converted.converted_value) };
            }
            updated = true;
        }

        // New elements are inserted in dst.
        for ndx in len_min - suffix_len..len_src - suffix_len {
            let converted = self.convert(src_values.get_any(ndx), update_out.as_deref_mut()); // Throws
            let dst_ndx = dst_values.len() - suffix_len; // Throws
            // Throws
            if converted.requires_new_embedded_object {
                self.track(&converted.src_embedded_to_check, &link_list().create_and_insert(dst_ndx));
            } else if !is_link_to_deleted_object(&converted.converted_value) {
                // SAFETY: the data of the value is in the source.
                unsafe { dst.insert_any(dst_ndx, converted.converted_value) };
            }
            updated = true;
        }
        // Excess elements are removed from dst.
        if dst_values.len() > len_src {
            dst.remove_range(len_src - suffix_len, dst_values.len() - suffix_len); // Throws
            updated = true;
        }
        while let Some(ndx) = dst_to_erase.pop() {
            link_list().remove(ndx); // Throws
        }
        if let Some(update_out) = update_out.filter(|_| updated) {
            *update_out = true;
        }
    }

    /// `copy_set(src, dst, update_out)`
    fn copy_set(&self, src: &SetBase, dst: &SetBase, mut update_out: Option<&mut bool>) {
        let (src_values, dst_values) = (&src.collection, &dst.collection);
        let mut sorted_src = LocalVec::<usize>::new();
        let mut sorted_dst = LocalVec::<usize>::new();
        let mut changes = Changes::new();
        src_values.sort(&mut sorted_src, true); // Throws
        dst_values.sort(&mut sorted_dst, true); // Throws

        let mut dst_ndx = 0;
        let mut src_ndx = 0;
        while src_ndx < sorted_src.len() {
            if dst_ndx == sorted_dst.len() {
                // Past the end of dst: every remaining src item is added.
                sorted_src[src_ndx..].iter().for_each(|&ndx| changes.to_insert.push(ndx)); // Throws
                break;
            }
            let ndx_in_src = sorted_src[src_ndx];
            let src_value = src_values.get_any(ndx_in_src); // Throws
            while dst_ndx < sorted_dst.len() {
                let ndx_in_dst = sorted_dst[dst_ndx];
                let dst_value = dst_values.get_any(ndx_in_dst); // Throws
                let cmp = self.cmp(src_value, dst_value, update_out.as_deref_mut()); // Throws
                if cmp > 0 {
                    changes.to_delete.push(ndx_in_dst); // Throws
                    dst_ndx += 1;
                    continue;
                }
                if cmp == 0 {
                    dst_ndx += 1;
                } else {
                    changes.to_insert.push(ndx_in_src); // Throws
                }
                src_ndx += 1;
                break;
            }
        }
        sorted_dst[dst_ndx..].iter().for_each(|&ndx| changes.to_delete.push(ndx)); // Throws

        // std::sort: the result is the same for any sort of distinct indices.
        changes.to_delete.sort_unstable();
        for &ndx in changes.to_delete.iter().rev() {
            // SAFETY: C++ erases by a value that is in the set, too.
            unsafe { dst.erase_any(dst_values.get_any(ndx)) }; // Throws
        }
        for &ndx in changes.to_insert.iter() {
            let converted = self.convert(src_values.get_any(ndx), update_out.as_deref_mut()); // Throws
            // SAFETY: the data of the value is in the source.
            unsafe { dst.insert_any(converted.converted_value) }; // Throws
        }
        changes.report(update_out);
    }

    /// `copy_dictionary(src, dst, update_out)`
    fn copy_dictionary(&self, src: &Dictionary, dst: &Dictionary, mut update_out: Option<&mut bool>) {
        let mut changes = Changes::new();
        let mut dst_ndx = 0;
        let mut src_ndx = 0;
        while src_ndx < src.len() {
            if dst_ndx == dst.len() {
                // Past the end of dst: every remaining src item is added.
                while src_ndx < src.len() {
                    changes.to_insert.push(src_ndx); // Throws
                    src_ndx += 1;
                }
                break;
            }
            let (src_key, src_value) = src.get_pair(src_ndx); // Throws
            while dst_ndx < dst.len() {
                let (dst_key, dst_value) = dst.get_pair(dst_ndx); // Throws
                let cmp = compare(&src_key, &dst_key);
                if cmp > 0 {
                    changes.to_delete.push(dst_ndx); // Throws
                    dst_ndx += 1;
                    continue;
                }
                // For the same key: do the values differ?
                if cmp < 0 || self.cmp(src_value, dst_value, update_out.as_deref_mut()) != 0 {
                    changes.to_insert.push(src_ndx); // Throws
                }
                if cmp == 0 {
                    dst_ndx += 1;
                }
                src_ndx += 1;
                break;
            }
        }
        // The dst items left over are not in src.
        while dst_ndx < dst.len() {
            changes.to_delete.push(dst_ndx); // Throws
            dst_ndx += 1;
        }

        for &ndx in changes.to_delete.iter().rev() {
            dst.erase_at(ndx); // Throws
        }
        for &ndx in changes.to_insert.iter() {
            let (key, value) = src.get_pair(ndx); // Throws
            let converted = self.convert(value, update_out.as_deref_mut()); // Throws
            // SAFETY: the data of the key and the value is in the source.
            unsafe {
                if converted.requires_new_embedded_object {
                    self.track(&converted.src_embedded_to_check, &dst.create_and_insert(key)); // Throws
                } else {
                    dst.insert(key, converted.converted_value); // Throws
                }
            }
        }
        changes.report(update_out);
    }

    /// `copy_value(src_obj, dst_obj, update_out)`: copies the value of the column.
    fn copy_value(&self, src_obj: &Obj, dst_obj: &Obj, update_out: Option<&mut bool>) {
        let (src_col, dst_col) = (self.src_col, self.dst_col);
        let copy_mixed_list = || {
            LstMixed::with_owner(src_obj, src_col, |src| {
                LstMixed::with_owner(dst_obj, dst_col, |dst| handle_list_in_mixed(self, src, dst))
            }) // Throws
        };
        let attrs = col_attrs(src_col);
        if attrs & ATTR_LIST != 0 {
            let src = src_obj.list(src_col); // Throws
            let dst = dst_obj.list(dst_col); // Throws
            // Throws
            if src.data_type() == COL_TYPE_MIXED {
                copy_mixed_list();
            } else {
                self.copy_list(&src, &dst, update_out);
            }
        } else if attrs & ATTR_DICTIONARY != 0 {
            let copy = |src: &Dictionary, dst: &Dictionary| {
                if src.value_type() == COL_TYPE_MIXED {
                    handle_dictionary_in_mixed(self, src, dst);
                } else {
                    self.copy_dictionary(src, dst, update_out);
                }
            };
            // SAFETY: the objects are constructed, and have these columns.
            unsafe {
                Dictionary::with_updated_owner(src_obj, src_col, |src| {
                    Dictionary::with_updated_owner(dst_obj, dst_col, |dst| copy(src, dst))
                }) // Throws
            }
        } else if attrs & ATTR_SET != 0 {
            let src = src_obj.set(src_col); // Throws
            let dst = dst_obj.set(dst_col); // Throws
            self.copy_set(&src, &dst, update_out); // Throws
        } else {
            let src_value = src_obj.value(src_col); // Throws
            // Throws
            match nested_type(&src_value) {
                Some(CollectionType::List) => {
                    dst_obj.set_collection(dst_col, CollectionType::List);
                    copy_mixed_list();
                }
                Some(collection_type) => {
                    dst_obj.set_collection(dst_col, collection_type);
                    Dictionary::with_owner(src_obj, src_col, |src| {
                        Dictionary::with_owner(dst_obj, dst_col, |dst| handle_dictionary_in_mixed(self, src, dst))
                    });
                }
                None => {
                    let (cmp, converted) = self.convert_for(src_value, dst_obj.value(dst_col), update_out);
                    if cmp == 0 {
                        return;
                    }
                    if converted.requires_new_embedded_object {
                        let new_embedded = dst_obj.create_and_set_linked(dst_col, false);
                        self.track(&converted.src_embedded_to_check, &new_embedded);
                    } else {
                        dst_obj.set_value(dst_col, converted.converted_value, false);
                    }
                }
            }
        }
    }
}

/// The type of a value that is a nested collection.
fn nested_type(value: &Mixed) -> Option<CollectionType> {
    match value.data_type() {
        data_type::LIST => Some(CollectionType::List),
        data_type::DICTIONARY => Some(CollectionType::Dictionary),
        _ => None,
    }
}

/// The elements to add to a collection, as indices in the source, and those to delete, as indices in
/// the destination.
struct Changes {
    to_delete: LocalVec<usize>,
    to_insert: LocalVec<usize>,
}

impl Changes {
    fn new() -> Self {
        Changes { to_delete: LocalVec::new(), to_insert: LocalVec::new() }
    }

    fn report(&self, update_out: Option<&mut bool>) {
        if let Some(update_out) = update_out.filter(|_| !self.to_delete.is_empty() || !self.to_insert.is_empty()) {
            *update_out = true;
        }
    }
}

/// `InterRealmValueConverter(ConstTableRef, ColKey, ConstTableRef, ColKey, EmbeddedObjectConverter*)`,
/// as a base.
///
/// # Safety
/// `this` must be writable. The tables must be null, or accessors that their groups have for as long
/// as the converter is used.
#[export_name = "_ZN5realm10converters24InterRealmValueConverterC2ENS_13ConstTableRefENS_6ColKeyES2_S3_PNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn value_converter_c2<'a>(
    this: *mut ValueConverter<'a>,
    src_table: TableRef,
    src_col: i64,
    dst_table: TableRef,
    dst_col: i64,
    embedded_converter: Option<&'a EmbeddedObjectConverter>,
) {
    // SAFETY: same contract.
    unsafe { this.write(ValueConverter::new(src_table, src_col, dst_table, dst_col, embedded_converter)) } // Throws
}

/// The complete object constructor, which is the same.
///
/// # Safety
/// As for [`value_converter_c2`].
#[export_name = "_ZN5realm10converters24InterRealmValueConverterC1ENS_13ConstTableRefENS_6ColKeyES2_S3_PNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn value_converter_c1<'a>(
    this: *mut ValueConverter<'a>,
    src_table: TableRef,
    src_col: i64,
    dst_table: TableRef,
    dst_col: i64,
    embedded_converter: Option<&'a EmbeddedObjectConverter>,
) {
    // SAFETY: same contract.
    unsafe { value_converter_c2(this, src_table, src_col, dst_table, dst_col, embedded_converter) } // Throws
}

/// `void track_new_embedded(const Obj&, const Obj&) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter18track_new_embeddedERKNS_3ObjES4_"]
pub extern "C-unwind" fn track_new_embedded(this: &ValueConverter<'_>, src: &Obj, dst: &Obj) {
    this.track(src, dst) // Throws
}

/// `bool is_collection(Mixed) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter13is_collectionENS_5MixedE"]
pub extern "C-unwind" fn is_collection(_this: &ValueConverter<'_>, value: Mixed) -> bool {
    nested_type(&value).is_some()
}

/// `CollectionType to_collection_type(Mixed) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter18to_collection_typeENS_5MixedE"]
pub extern "C-unwind" fn to_collection_type(_this: &ValueConverter<'_>, value: Mixed) -> CollectionType {
    nested_type(&value).unwrap_or_else(|| {
        // REALM_UNREACHABLE()
        let (message, mut no_values) = (c"Unreachable code", [0; 2]);
        // SAFETY: both strings end with a zero, and the list of values is empty.
        unsafe {
            crate::terminate::terminate(message.as_ptr().cast(), OBJECT_CONVERTER_CPP.as_ptr(), 645, &mut no_values)
        }
    })
}

/// `int cmp_src_to_dst(Mixed src, Mixed dst, ConversionResult*, bool* did_update_out) const`
///
/// # Safety
/// The data of strings and binaries in the values must be readable.
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter14cmp_src_to_dstENS_5MixedES2_PNS1_16ConversionResultEPb"]
pub unsafe extern "C-unwind" fn cmp_src_to_dst(
    this: &ValueConverter<'_>,
    src: Mixed,
    dst: Mixed,
    converted_src_out: Option<&mut ConversionResult>,
    did_update_out: Option<&mut bool>,
) -> i32 {
    this.convert_and_cmp(src, dst, converted_src_out, did_update_out) // Throws
}

/// `void copy_list(const LstBase&, LstBase&, bool* update_out) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter9copy_listERKNS_7LstBaseERS2_Pb"]
pub(crate) extern "C-unwind" fn copy_list(
    this: &ValueConverter<'_>,
    src: &ListBase,
    dst: &ListBase,
    update_out: Option<&mut bool>,
) {
    this.copy_list(src, dst, update_out) // Throws
}

/// `void copy_set(const SetBase&, SetBase&, bool* update_out) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter8copy_setERKNS_7SetBaseERS2_Pb"]
pub(crate) extern "C-unwind" fn copy_set(
    this: &ValueConverter<'_>,
    src: &SetBase,
    dst: &SetBase,
    update_out: Option<&mut bool>,
) {
    this.copy_set(src, dst, update_out) // Throws
}

/// `void copy_dictionary(const Dictionary&, Dictionary&, bool* update_out) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter15copy_dictionaryERKNS_10DictionaryERS2_Pb"]
pub extern "C-unwind" fn copy_dictionary(
    this: &ValueConverter<'_>,
    src: &Dictionary,
    dst: &Dictionary,
    update_out: Option<&mut bool>,
) {
    this.copy_dictionary(src, dst, update_out) // Throws
}

/// `void copy_value(const Obj&, Obj&, bool* update_out)`
#[export_name = "_ZN5realm10converters24InterRealmValueConverter10copy_valueERKNS_3ObjERS2_Pb"]
pub extern "C-unwind" fn copy_value(
    this: &ValueConverter<'_>,
    src_obj: &Obj,
    dst_obj: &Obj,
    update_out: Option<&mut bool>,
) {
    this.copy_value(src_obj, dst_obj, update_out) // Throws
}

/// `void copy_list(const LstBase&, LstBase&) const`
#[export_name = "_ZNK5realm10converters24InterRealmValueConverter9copy_listERKNS_7LstBaseERS2_"]
pub(crate) extern "C-unwind" fn copy_list_any(this: &ValueConverter<'_>, src: &ListBase, dst: &ListBase) {
    // Throws
    if let Some(src) = src.collection().as_list_of_mixed() {
        let dst = dst.collection().as_list_of_mixed().expect("both lists have the same type");
        handle_list_in_mixed(this, src, dst);
    } else {
        this.copy_list(src, dst, None);
    }
}

// ---------------------------------------------------------------------------
// InterRealmObjectConverter

/// `InterRealmObjectConverter`: a converter for each column of a table.
#[repr(C)]
pub struct ObjectConverter<'a> {
    embedded_tracker: Option<&'a EmbeddedObjectConverter>,
    columns_cache: LocalVec<ValueConverter<'a>>,
}
const _: () = assert!(size_of::<ObjectConverter<'_>>() == L::IROC_SIZE);
const _: () = assert!(offset_of!(ObjectConverter<'_>, columns_cache) == L::IROC_m_columns_cache);

impl<'a> ObjectConverter<'a> {
    /// # Safety
    /// As for [`ValueConverter::new`].
    unsafe fn new(
        src_ref: TableRef,
        dst_ref: TableRef,
        embedded_tracker: Option<&'a EmbeddedObjectConverter>,
    ) -> Self {
        // SAFETY: same contract.
        let src_table = unsafe { Table::from_ref(&src_ref) }; // Throws
        let mut columns_cache = LocalVec::new();
        columns_cache.reserve(src_table.public_column_count()); // Throws
        // The primary key is the same already.
        for src_col in src_table.public_columns().filter(|&col| col != src_table.primary_key_col()) {
            // SAFETY: same contract.
            let dst_table = unsafe { Table::from_ref(&dst_ref) }; // Throws
            let dst_col = dst_table.column_key(src_table.column_name(src_col));
            // SAFETY: same contract.
            let make = || unsafe { ValueConverter::new(src_ref, src_col, dst_ref, dst_col, embedded_tracker) };
            columns_cache.emplace_back(make); // Throws
        }
        ObjectConverter { embedded_tracker, columns_cache }
    }

    fn copy(&self, src: &Obj, dst: &Obj, mut update_out: Option<&mut bool>) {
        for column in self.columns_cache.iter() {
            column.copy_value(src, dst, update_out.as_deref_mut()); // Throws
        }
    }
}

/// `InterRealmObjectConverter(ConstTableRef, TableRef, EmbeddedObjectConverter*)`, as a base.
///
/// # Safety
/// As for [`value_converter_c2`].
#[export_name = "_ZN5realm10converters25InterRealmObjectConverterC2ENS_13ConstTableRefENS_8TableRefEPNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn object_converter_c2<'a>(
    this: *mut ObjectConverter<'a>,
    src_table: TableRef,
    dst_table: TableRef,
    embedded_tracker: Option<&'a EmbeddedObjectConverter>,
) {
    // SAFETY: same contract.
    unsafe { this.write(ObjectConverter::new(src_table, dst_table, embedded_tracker)) } // Throws
}

/// The complete object constructor, which is the same.
///
/// # Safety
/// As for [`value_converter_c2`].
#[export_name = "_ZN5realm10converters25InterRealmObjectConverterC1ENS_13ConstTableRefENS_8TableRefEPNS0_23EmbeddedObjectConverterE"]
pub unsafe extern "C-unwind" fn object_converter_c1<'a>(
    this: *mut ObjectConverter<'a>,
    src_table: TableRef,
    dst_table: TableRef,
    embedded_tracker: Option<&'a EmbeddedObjectConverter>,
) {
    // SAFETY: same contract.
    unsafe { object_converter_c2(this, src_table, dst_table, embedded_tracker) } // Throws
}

/// `void copy(const Obj& src, Obj& dst, bool* update_out)`
#[export_name = "_ZN5realm10converters25InterRealmObjectConverter4copyERKNS_3ObjERS2_Pb"]
pub extern "C-unwind" fn object_converter_copy(
    this: &ObjectConverter<'_>,
    src: &Obj,
    dst: &Obj,
    update_out: Option<&mut bool>,
) {
    this.copy(src, dst, update_out) // Throws
}
