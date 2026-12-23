//! Lookups: `IndexArray::index_string*`, the `from_list*` helpers for lists
//! of object keys, the case-insensitive and prefix searches, and
//! `SortedListComparator`.

use super::vec::{CVec, LocalVec};
use super::*;
use core::mem::ManuallyDrop;

/// `IndexMethod`
pub(super) const INDEX_FIND_FIRST: u8 = 0;
pub(super) const INDEX_FIND_ALL_NOCOPY: u8 = 1;
pub(super) const INDEX_COUNT: u8 = 3;

/// A non-owning handle on an `IntegerColumn` passed by reference.
#[inline]
pub(super) unsafe fn col_ref(p: *const u8) -> ManuallyDrop<BTree> {
    ManuallyDrop::new(BTree::from_raw(p as *mut u8))
}

#[inline]
unsafe fn cbegin(c: &BTree) -> ColIter {
    ColIter { tree: c.raw(), pos: 0 }
}
#[inline]
unsafe fn cend(c: &BTree) -> ColIter {
    ColIter { tree: c.raw(), pos: c.size() }
}
#[inline]
unsafe fn deref(it: ColIter) -> i64 {
    col_at(&col_ref(it.tree), it.pos)
}

// ---------------------------------------------------------------------------
// SortedListComparator
// ---------------------------------------------------------------------------

/// `SortedListComparator` is `{ const ClusterColumn m_column; }`.
type Slc = ClusterColumn;

#[inline]
unsafe fn value_of(col: &ClusterColumn, key: i64) -> Mixed {
    let mut m = mixed_null();
    column::get_value(&mut m, col, key);
    m
}

/// `bool SortedListComparator::operator()(int64_t key_value, const Mixed& b)`
#[export_name = "_ZN5realm20SortedListComparatorclElRKNS_5MixedE"]
pub unsafe extern "C-unwind" fn slc_less_key_value(this: *mut Slc, key_value: i64, b: *const Mixed) -> bool {
    let a = value_of(&*this, key_value);
    let b = &*b;
    if mixed_is_null(&a) && !mixed_is_null(b) {
        return true;
    } else if mixed_is_null(b) && !mixed_is_null(&a) {
        return false;
    } else if mixed_is_null(&a) && mixed_is_null(b) {
        return false;
    }
    mixed_compare(&a, b) < 0
}

/// `bool SortedListComparator::operator()(const Mixed& a, int64_t key_value)`
#[export_name = "_ZN5realm20SortedListComparatorclERKNS_5MixedEl"]
pub unsafe extern "C-unwind" fn slc_less_value_key(this: *mut Slc, a: *const Mixed, key_value: i64) -> bool {
    let b = value_of(&*this, key_value);
    let a = &*a;
    if mixed_is_null(a) && !mixed_is_null(&b) {
        return true;
    } else if mixed_is_null(&b) && !mixed_is_null(a) {
        return false;
    } else if mixed_is_null(a) && mixed_is_null(&b) {
        return false;
    }
    mixed_compare(a, &b) < 0
}

/// `IntegerColumn::const_iterator SortedListComparator::find_start_of_unsorted(
/// const Mixed& value, const IntegerColumn& key_values) const`
#[export_name = "_ZNK5realm20SortedListComparator22find_start_of_unsortedERKNS_5MixedERKNS_13IntegerColumnE"]
pub unsafe extern "C-unwind" fn find_start_of_unsorted(this: *const Slc, value: *const Mixed, key_values: *const u8) -> ColIter {
    let col = &*this;
    let value = &*value;
    let kv = col_ref(key_values);
    if kv.size() >= 2 {
        let first = value_of(col, kv.get_inline(0));
        let last = value_of(col, kv.get_inline(kv.size() - 1));
        if mixed_eq(&first, &last) {
            if mixed_compare(value, &first) <= 0 {
                return cbegin(&kv);
            } else {
                return cend(&kv);
            }
        }
    }

    let mut it = cbegin(&kv);
    let end = cend(&kv);
    let mut first_greater = end;
    while it.pos != end.pos {
        let val_it = value_of(col, deref(it));
        let cmp = mixed_compare(&val_it, value);
        if cmp == 0 {
            return it;
        }
        if cmp > 0 && first_greater.pos == end.pos {
            first_greater = it;
        }
        it.pos += 1;
    }
    first_greater
}

/// `IntegerColumn::const_iterator SortedListComparator::find_end_of_unsorted(
/// const Mixed& value, const IntegerColumn& key_values, const_iterator begin) const`
#[export_name = "_ZNK5realm20SortedListComparator20find_end_of_unsortedERKNS_5MixedERKNS_13IntegerColumnENS_21IntegerColumnIteratorE"]
pub unsafe extern "C-unwind" fn find_end_of_unsorted(
    this: *const Slc,
    value: *const Mixed,
    key_values: *const u8,
    begin: ColIter,
) -> ColIter {
    let col = &*this;
    let value = &*value;
    let kv = col_ref(key_values);
    let end = cend(&kv);
    let mut begin = begin;
    if begin.pos != end.pos && (end.pos as isize).wrapping_sub(begin.pos as isize) > 0 {
        // optimization: check the last element first
        let last = value_of(col, deref(ColIter { tree: end.tree, pos: end.pos.wrapping_sub(1) }));
        if mixed_eq(&last, value) {
            return cend(&kv);
        }
    }
    while begin.pos != end.pos {
        let val_it = value_of(col, deref(begin));
        if mixed_compare(value, &val_it) != 0 {
            return begin;
        }
        begin.pos += 1;
    }
    end
}

// ---------------------------------------------------------------------------
// from_list<method>
// ---------------------------------------------------------------------------

unsafe fn from_list<const M: u8>(value: &Mixed, result_ref: *mut InternalFindResult, key_values: *const u8, column: &ClusterColumn) -> i64 {
    let slc: Slc = *column;
    let kv = col_ref(key_values);
    let it_end = cend(&kv);
    let lower = find_start_of_unsorted(&slc, value, key_values);
    match M {
        INDEX_FIND_FIRST => {
            if lower.pos == it_end.pos {
                return NULL_KEY;
            }
            let first_key_value = deref(lower);
            let actual = value_of(column, first_key_value);
            if !mixed_eq(&actual, value) {
                return NULL_KEY;
            }
            first_key_value
        }
        INDEX_COUNT => {
            if lower.pos == it_end.pos {
                return 0;
            }
            let first_key_value = deref(lower);
            let actual = value_of(column, first_key_value);
            if !mixed_eq(&actual, value) {
                return 0;
            }
            let upper = find_end_of_unsorted(&slc, value, key_values, lower);
            upper.pos.wrapping_sub(lower.pos) as i64
        }
        _ => {
            if lower.pos == it_end.pos {
                return FIND_RES_NOT_FOUND;
            }
            let first_key = deref(lower);
            let mut actual = value_of(column, first_key);
            if !mixed_eq(&actual, value) {
                return FIND_RES_NOT_FOUND;
            }
            // Optimization: check the last entry before trying upper bound.
            let mut upper = it_end;
            upper.pos = upper.pos.wrapping_sub(1);
            // Single result if upper matches lower
            if upper.pos == lower.pos {
                (*result_ref).payload = deref(lower);
                return FIND_RES_SINGLE;
            }
            // Check string value at upper, if equal return matches in (lower, upper]
            let last_key = deref(upper);
            actual = value_of(column, last_key);
            if mixed_eq(&actual, value) {
                (*result_ref).payload = kv.get_ref() as i64;
                (*result_ref).start_ndx = lower.pos;
                (*result_ref).end_ndx = upper.pos + 1; // one past last match
                return FIND_RES_COLUMN;
            }
            // Last result is not equal, find the upper bound of the range of results.
            upper = find_end_of_unsorted(&slc, value, key_values, lower);
            (*result_ref).payload = kv.get_ref() as i64;
            (*result_ref).start_ndx = lower.pos;
            (*result_ref).end_ndx = upper.pos;
            FIND_RES_COLUMN
        }
    }
}

macro_rules! from_list_export {
    ($name:ident, $sym:literal, $m:expr) => {
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(
            _this: *const u8,
            value: *const Mixed,
            result_ref: *mut InternalFindResult,
            key_values: *const u8,
            column: *const ClusterColumn,
        ) -> i64 {
            from_list::<{ $m }>(&*value, result_ref, key_values, &*column)
        }
    };
}
from_list_export!(
    from_list_find_first,
    "_ZNK5realm10IndexArray9from_listILNS_11IndexMethodE0EEElRKNS_5MixedERNS_18InternalFindResultERKNS_13IntegerColumnERKNS_13ClusterColumnE",
    INDEX_FIND_FIRST
);
from_list_export!(
    from_list_find_all_nocopy,
    "_ZNK5realm10IndexArray9from_listILNS_11IndexMethodE1EEElRKNS_5MixedERNS_18InternalFindResultERKNS_13IntegerColumnERKNS_13ClusterColumnE",
    INDEX_FIND_ALL_NOCOPY
);
from_list_export!(
    from_list_count,
    "_ZNK5realm10IndexArray9from_listILNS_11IndexMethodE3EEElRKNS_5MixedERNS_18InternalFindResultERKNS_13IntegerColumnERKNS_13ClusterColumnE",
    INDEX_COUNT
);

/// `from_list_full_word<method>(result_ref, key_values)`
unsafe fn from_list_full_word<const M: u8>(result_ref: *mut InternalFindResult, kv: &BTree) -> i64 {
    match M {
        INDEX_FIND_FIRST => kv.get_inline(0),
        INDEX_COUNT => kv.size() as i64,
        _ => {
            (*result_ref).payload = kv.get_ref() as i64;
            (*result_ref).start_ndx = 0;
            (*result_ref).end_ndx = kv.size();
            FIND_RES_COLUMN
        }
    }
}

// ---------------------------------------------------------------------------
// index_string<method>
// ---------------------------------------------------------------------------

/// `int64_t IndexArray::index_string<method>(const Mixed&, InternalFindResult&,
/// const ClusterColumn&) const`
unsafe fn index_string<const M: u8>(this: ArrayPtr, value: &Mixed, result_ref: *mut InternalFindResult, column: &ClusterColumn) -> i64 {
    let first = M == INDEX_FIND_FIRST;
    let get_count = M == INDEX_COUNT;
    let allnocopy = M == INDEX_FIND_ALL_NOCOPY;
    let local_not_found = if allnocopy {
        FIND_RES_NOT_FOUND
    } else if first {
        NULL_KEY
    } else {
        0
    };

    let alloc = alloc_of(this);
    let mut data: *const u8 = this.data();
    let mut width = this.width() as usize;
    let mut is_inner_node = array_is_inner(this);
    let mut stringoffset = 0usize;

    let mut buffer = [0u8; 16];
    let index_data = index_data(value, &mut buffer);

    // Create 4 byte index key
    let mut key = create_key_at(index_data, stringoffset);

    loop {
        // Get subnode table
        let offsets_ref = get_direct(data, width, 0) as usize;

        // Find the position matching the key
        let offsets_header = translate_ref(alloc, offsets_ref);
        let offsets_data = data_from_header(offsets_header);
        let offsets_size = size_from_header(offsets_header);
        let pos = bound32(offsets_data, offsets_size, key as i64, false);

        // If key is outside range, we know there can be no match
        if pos == offsets_size {
            return local_not_found;
        }

        // Get entry under key
        let pos_refs = pos + 1; // first entry in refs points to offsets
        let r = get_direct(data, width, pos_refs) as u64;

        if is_inner_node {
            // Set vars for next iteration
            let header = translate_ref(alloc, r as usize);
            data = data_from_header(header);
            width = width_from_header(header);
            is_inner_node = is_inner_from_header(header);
            continue;
        }

        let stored_key = get_direct32(offsets_data, pos) as i32;

        if stored_key != key {
            return local_not_found;
        }

        // Literal row index (tagged)
        if r & 1 != 0 {
            let key_value = (r >> 1) as i64;

            let a = if column.full_word {
                mixed_from_sd(reconstruct_string(stringoffset, key, index_data))
            } else {
                value_of(column, key_value)
            };
            if mixed_eq(&a, value) {
                (*result_ref).payload = key_value;
                return if first {
                    key_value
                } else if get_count {
                    1
                } else {
                    FIND_RES_SINGLE
                };
            }
            return local_not_found;
        }

        let sub_header = translate_ref(alloc, r as usize);
        let sub_isindex = context_flag_from_header(sub_header);

        // List of row indices with common prefix up to this point, in sorted order.
        if !sub_isindex {
            int_col!(sub, alloc, r as usize);
            if column.full_word {
                return from_list_full_word::<M>(result_ref, &sub);
            }
            return from_list::<M>(value, result_ref, sub.raw(), column);
        }

        // Recurse into sub-index;
        let header = sub_header;
        data = data_from_header(header);
        width = width_from_header(header);
        is_inner_node = is_inner_from_header(header);

        // Go to next key part of the string. If the offset exceeds the string length, the key will be 0
        stringoffset += 4;

        // Update 4 byte index key
        key = create_key_at(index_data, stringoffset);
    }
}

#[inline]
fn unused_result() -> InternalFindResult {
    InternalFindResult { payload: 0, start_ndx: 0, end_ndx: 0 }
}

/// `ObjKey IndexArray::index_string_find_first(const Mixed&, const ClusterColumn&) const`
#[export_name = "_ZNK5realm10IndexArray23index_string_find_firstERKNS_5MixedERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_find_first(this: *mut u8, value: *const Mixed, column: *const ClusterColumn) -> i64 {
    let mut unused = unused_result();
    index_string::<INDEX_FIND_FIRST>(ArrayPtr(this), &*value, &mut unused, &*column)
}

/// `FindRes IndexArray::index_string_find_all_no_copy(const Mixed&, const
/// ClusterColumn&, InternalFindResult&) const`
#[export_name = "_ZNK5realm10IndexArray29index_string_find_all_no_copyERKNS_5MixedERKNS_13ClusterColumnERNS_18InternalFindResultE"]
pub unsafe extern "C-unwind" fn index_string_find_all_no_copy(
    this: *mut u8,
    value: *const Mixed,
    column: *const ClusterColumn,
    result: *mut InternalFindResult,
) -> i32 {
    index_string::<INDEX_FIND_ALL_NOCOPY>(ArrayPtr(this), &*value, result, &*column) as i32
}

/// `size_t IndexArray::index_string_count(const Mixed&, const ClusterColumn&) const`
#[export_name = "_ZNK5realm10IndexArray18index_string_countERKNS_5MixedERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_count(this: *mut u8, value: *const Mixed, column: *const ClusterColumn) -> usize {
    let mut unused = unused_result();
    index_string::<INDEX_COUNT>(ArrayPtr(this), &*value, &mut unused, &*column) as usize
}

/// `void IndexArray::index_string_find_all(std::vector<ObjKey>&, const Mixed&,
/// const ClusterColumn&, bool case_insensitive) const`
#[export_name = "_ZNK5realm10IndexArray21index_string_find_allERSt6vectorINS_6ObjKeyESaIS2_EERKNS_5MixedERKNS_13ClusterColumnEb"]
pub unsafe extern "C-unwind" fn index_string_find_all(
    this: *mut u8,
    result: *mut CVec<i64>,
    value: *const Mixed,
    column: *const ClusterColumn,
    case_insensitive: i32,
) {
    if case_insensitive as u8 != 0 && mixed_is_string(&*value) {
        index_string_all_ins(this, mixed_get_string(&*value), result, column);
    } else {
        index_string_all(this, value, result, column);
    }
}

// ---------------------------------------------------------------------------
// from_list_all / index_string_all
// ---------------------------------------------------------------------------

/// `void IndexArray::from_list_all(const Mixed&, std::vector<ObjKey>&, const
/// IntegerColumn& rows, const ClusterColumn&) const`
#[export_name = "_ZNK5realm10IndexArray13from_list_allERKNS_5MixedERSt6vectorINS_6ObjKeyESaIS5_EERKNS_13IntegerColumnERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn from_list_all(
    _this: *const u8,
    value: *const Mixed,
    result: *mut CVec<i64>,
    rows: *const u8,
    column: *const ClusterColumn,
) {
    let column = &*column;
    let result = &mut *result;
    let r = col_ref(rows);
    if column.full_word {
        result.reserve(r.size());
        let mut it = cbegin(&r);
        while it.pos != cend(&r).pos {
            result.push(deref(it));
            it.pos += 1;
        }
        return;
    }

    let slc: Slc = *column;
    let it_end = cend(&r);
    let lower = find_start_of_unsorted(&slc, value, rows);
    if lower.pos == it_end.pos {
        return;
    }

    let key = deref(lower);
    let a = value_of(column, key);
    if !mixed_eq(&a, &*value) {
        return;
    }

    let upper = find_end_of_unsorted(&slc, value, rows, lower);

    // Copy all matches into result column
    let sz = result.len() + upper.pos.wrapping_sub(lower.pos);
    result.reserve(sz);
    let mut it = lower;
    while it.pos != upper.pos {
        result.push(deref(it));
        it.pos += 1;
    }
}

/// `void IndexArray::index_string_all(const Mixed&, std::vector<ObjKey>&,
/// const ClusterColumn&) const`
#[export_name = "_ZNK5realm10IndexArray16index_string_allERKNS_5MixedERSt6vectorINS_6ObjKeyESaIS5_EERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_all(this: *mut u8, value: *const Mixed, result: *mut CVec<i64>, column: *const ClusterColumn) {
    let this_a = ArrayPtr(this);
    let col = &*column;
    let alloc = alloc_of(this_a);
    let mut data: *const u8 = this_a.data();
    let mut width = this_a.width() as usize;
    let mut is_inner_node = array_is_inner(this_a);
    let mut stringoffset = 0usize;

    let mut buffer = [0u8; 16];
    let index_data = index_data(&*value, &mut buffer);
    // Create 4 byte index key
    let mut key = create_key_at(index_data, stringoffset);

    loop {
        // Get subnode table
        let offsets_ref = get_direct(data, width, 0) as usize;

        // Find the position matching the key
        let offsets_header = translate_ref(alloc, offsets_ref);
        let offsets_data = data_from_header(offsets_header);
        let offsets_size = size_from_header(offsets_header);
        let pos = bound32(offsets_data, offsets_size, key as i64, false);

        // If key is outside range, we know there can be no match
        if pos == offsets_size {
            return;
        }

        // Get entry under key
        let pos_refs = pos + 1; // first entry in refs points to offsets
        let r = get_direct(data, width, pos_refs) as u64;

        if is_inner_node {
            // Set vars for next iteration
            let header = translate_ref(alloc, r as usize);
            data = data_from_header(header);
            width = width_from_header(header);
            is_inner_node = is_inner_from_header(header);
            continue;
        }

        let stored_key = get_direct32(offsets_data, pos) as i32;

        if stored_key != key {
            return;
        }

        // Literal row index (tagged)
        if r & 1 != 0 {
            let k = (r >> 1) as i64;
            if col.full_word || mixed_eq(&value_of(col, k), &*value) {
                (*result).push(k);
                return;
            }
            return;
        }

        let sub_header = translate_ref(alloc, r as usize);
        let sub_isindex = context_flag_from_header(sub_header);

        // List of row indices with common prefix up to this point, in sorted order.
        if !sub_isindex {
            int_col!(sub, alloc, r as usize);
            return from_list_all(this, value, result, sub.raw(), column);
        }

        // Recurse into sub-index;
        let header = sub_header;
        data = data_from_header(header);
        width = width_from_header(header);
        is_inner_node = is_inner_from_header(header);

        // Go to next key part of the string. If the offset exceeds the string length, the key will be 0
        stringoffset += 4;

        // Update 4 byte index key
        key = create_key_at(index_data, stringoffset);
    }
}

// ---------------------------------------------------------------------------
// Case-insensitive search
// ---------------------------------------------------------------------------

/// A `util::Optional<std::string>` built in place in a caller-provided slot
/// that never moves; destroyed when the slot's guard drops.
struct OptSlot<'a> {
    p: *mut u8,
    _buf: core::marker::PhantomData<&'a mut [u64; L::OptionalStdString_SIZE / 8]>,
}
impl<'a> OptSlot<'a> {
    /// `util::Optional<std::string> case_map(StringData, bool)` into `buf`.
    unsafe fn case_map(buf: &'a mut [u64; L::OptionalStdString_SIZE / 8], value: StringData, upper: bool) -> Self {
        let p: *mut u8 = buf.as_mut_ptr().cast();
        crate::unicode::case_map(p, value, upper as i32);
        OptSlot { p, _buf: core::marker::PhantomData }
    }
    /// Copy construction (`std::optional<std::string>(const&)`): a heap
    /// buffer of exactly the length when it does not fit the short buffer.
    unsafe fn copy(buf: &'a mut [u64; L::OptionalStdString_SIZE / 8], src: &OptSlot) -> Self {
        let p: *mut u8 = buf.as_mut_ptr().cast();
        let engaged = *src.p.add(L::OptionalStdString_engaged) != 0;
        if engaged {
            crate::unicode::std_string_from_bytes(p, sd_bytes(sd_from_string(src.p)));
        }
        *p.add(L::OptionalStdString_engaged) = engaged as u8;
        OptSlot { p, _buf: core::marker::PhantomData }
    }
    #[inline]
    unsafe fn engaged(&self) -> bool {
        *self.p.add(L::OptionalStdString_engaged) != 0
    }
    #[inline]
    unsafe fn sd(&self) -> StringData {
        sd_from_opt(self.p)
    }
    /// `optional<string> == optional<string>`
    unsafe fn eq(&self, other: &OptSlot) -> bool {
        if self.engaged() != other.engaged() {
            return false;
        }
        !self.engaged() || sd_bytes(sd_from_string(self.p)) == sd_bytes(sd_from_string(other.p))
    }
    /// `optional<string> == StringData` → `lhs && StringData(*lhs) == rhs`
    unsafe fn eq_sd(&self, rhs: StringData) -> bool {
        self.engaged() && sd_eq(sd_from_string(self.p), rhs)
    }
}
impl Drop for OptSlot<'_> {
    fn drop(&mut self) {
        unsafe {
            if self.engaged() {
                crate::unicode::std_string_dispose(self.p);
            }
        }
    }
}

/// `void IndexArray::from_list_all_ins(StringData upper_value,
/// std::vector<ObjKey>&, const IntegerColumn& rows, const ClusterColumn&) const`
#[export_name = "_ZNK5realm10IndexArray17from_list_all_insENS_10StringDataERSt6vectorINS_6ObjKeyESaIS3_EERKNS_13IntegerColumnERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn from_list_all_ins(
    _this: *const u8,
    upper_value: StringData,
    result: *mut CVec<i64>,
    rows: *const u8,
    column: *const ClusterColumn,
) {
    let column = &*column;
    let result = &mut *result;
    let r = col_ref(rows);
    // optimization for the most common case, where all the strings under a given subindex are equal
    let first = value_of(column, deref(cbegin(&r)));
    let last = value_of(column, deref(ColIter { tree: r.raw(), pos: cend(&r).pos.wrapping_sub(1) }));
    if mixed_eq(&first, &last) {
        if !mixed_is_string(&first) {
            return;
        }
        let mut buf = [0u64; L::OptionalStdString_SIZE / 8];
        let first_str_upper = OptSlot::case_map(&mut buf, mixed_get_string(&first), true);
        // optional<string> != StringData → !lhs || StringData(*lhs) != rhs
        if !first_str_upper.engaged() || !sd_eq(sd_from_string(first_str_upper.p), upper_value) {
            return;
        }

        let sz = result.len() + r.size();
        result.reserve(sz);
        let mut it = cbegin(&r);
        while it.pos != cend(&r).pos {
            result.push(deref(it));
            it.pos += 1;
        }
        return;
    }

    // special case for very long strings, where they might have a common prefix and end up in the
    // same subindex column, but still not be identical
    let mut it = cbegin(&r);
    while it.pos != cend(&r).pos {
        let key = deref(it);
        let val = value_of(column, key);
        if mixed_is_string(&val) {
            let mut buf = [0u64; L::OptionalStdString_SIZE / 8];
            let upper_str = OptSlot::case_map(&mut buf, mixed_get_string(&val), true);
            if upper_str.eq_sd(upper_value) {
                result.push(key);
            }
        }
        it.pos += 1;
    }
}

/// `SearchList::Item`
#[repr(C)]
#[derive(Clone, Copy)]
struct Item {
    header: *const u8,
    string_offset: usize,
    key: i32,
}
const _: () = assert!(core::mem::size_of::<Item>() == 24);

/// `replicate_4_lsb_x8(i)`
#[inline]
fn replicate_4_lsb_x8(mut i: u32) -> u32 {
    i = i.wrapping_mul(0x204081);
    i &= 0x1010101;
    i = i.wrapping_mul(0xff);
    i
}

/// `generate_key(upper, lower, permutation)` → `select_from_mask`
#[inline]
fn generate_key(upper: i32, lower: i32, permutation: i32) -> i32 {
    let mask = replicate_4_lsb_x8(permutation as u32) as i32;
    upper ^ ((upper ^ lower) & mask)
}

/// `SearchList::num_permutations`
const NUM_PERMUTATIONS: i32 = 1 << 4;

/// `struct SearchList` (anonymous namespace). The C++ declares `m_items`,
/// `m_upper_value`, `m_lower_value`, `m_keys_seen` and destroys them in
/// reverse; Rust drops fields in declaration order, so they are listed
/// reversed here.
struct SearchList<'a> {
    keys_seen: LocalVec<i32>,
    lower_value: OptSlot<'a>,
    upper_value: OptSlot<'a>,
    items: LocalVec<Item>,
}

impl<'a> SearchList<'a> {
    unsafe fn add_all_for_level(&mut self, header: *const u8, string_offset: usize) {
        self.keys_seen.0.clear();
        let upper_key = create_key_at(self.upper_value.sd(), string_offset);
        let lower_key = create_key_at(self.lower_value.sd(), string_offset);
        for p in 0..NUM_PERMUTATIONS {
            let key = generate_key(upper_key, lower_key, p);
            let new_key = !self.keys_seen.0.as_mut_slice().contains(&key);
            if new_key {
                self.keys_seen.0.push(key);
                self.add_next(header, string_offset, key);
            }
        }
    }
    unsafe fn empty(&self) -> bool {
        self.items.0.is_empty()
    }
    unsafe fn get_next(&mut self) -> Item {
        let v = &mut self.items.0;
        let item = v.at(v.len() - 1);
        v.end = v.end.sub(1);
        item
    }
    unsafe fn add_next(&mut self, header: *const u8, string_offset: usize, key: i32) {
        self.items.0.push(Item { header, string_offset, key });
    }
}

/// `void IndexArray::index_string_all_ins(StringData, std::vector<ObjKey>&,
/// const ClusterColumn&) const`
#[export_name = "_ZNK5realm10IndexArray20index_string_all_insENS_10StringDataERSt6vectorINS_6ObjKeyESaIS3_EERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_all_ins(this: *mut u8, value: StringData, result: *mut CVec<i64>, column: *const ClusterColumn) {
    let this_a = ArrayPtr(this);
    let col = &*column;
    let alloc = alloc_of(this_a);

    let mut ub = [0u64; L::OptionalStdString_SIZE / 8];
    let upper_value = OptSlot::case_map(&mut ub, value, true);
    let mut lb = [0u64; L::OptionalStdString_SIZE / 8];
    let lower_value = OptSlot::case_map(&mut lb, value, false);

    // SearchList search_list(upper_value, lower_value);
    let mut sub_buf = [0u64; L::OptionalStdString_SIZE / 8];
    let mut slb_buf = [0u64; L::OptionalStdString_SIZE / 8];
    let mut search_list = {
        let items = LocalVec(CVec::<Item>::new());
        let su = OptSlot::copy(&mut sub_buf, &upper_value);
        // If the next copy throws, `su` and `items` are destroyed by unwinding.
        let sl = OptSlot::copy(&mut slb_buf, &lower_value);
        let mut keys_seen = LocalVec(CVec::<i32>::new());
        // m_keys_seen.reserve(num_permutations) runs in the constructor body:
        // if it throws, the members built so far are destroyed (here, by the
        // locals' drops in reverse order).
        keys_seen.0.reserve(NUM_PERMUTATIONS as usize);
        SearchList { items, upper_value: su, lower_value: sl, keys_seen }
    };

    let top_header = header_from_data(this_a.data());
    search_list.add_all_for_level(top_header, 0);

    while !search_list.empty() {
        let item = search_list.get_next();

        let header = item.header;
        let string_offset = item.string_offset;
        let key = item.key;
        let data = data_from_header(header);
        let width = width_from_header(header);
        let is_inner_node = is_inner_from_header(header);

        // Get subnode table
        let offsets_ref = get_direct(data, width, 0) as usize;

        // Find the position matching the key
        let offsets_header = translate_ref(alloc, offsets_ref);
        let offsets_data = data_from_header(offsets_header);
        let offsets_size = size_from_header(offsets_header);
        let pos = bound32(offsets_data, offsets_size, key as i64, false);

        // If key is outside range, we know there can be no match
        if pos == offsets_size {
            continue;
        }

        // Get entry under key
        let pos_refs = pos + 1; // first entry in refs points to offsets
        let r = get_direct(data, width, pos_refs) as u64;

        if is_inner_node {
            // Set vars for next iteration
            let inner_header = translate_ref(alloc, r as usize);
            search_list.add_next(inner_header, string_offset, key);
            continue;
        }

        let stored_key = get_direct32(offsets_data, pos) as i32;

        if stored_key != key {
            continue;
        }

        // Literal row index (tagged)
        if r & 1 != 0 {
            let k = (r >> 1) as i64;

            // The buffer is needed when for when this is an integer index.
            let mut buffer = [0u8; 16];
            let v = value_of(col, k);
            let s = index_data(&v, &mut buffer);
            let mut b = [0u64; L::OptionalStdString_SIZE / 8];
            let upper_str = OptSlot::case_map(&mut b, s, true);
            if upper_str.eq(&upper_value) {
                (*result).push(k);
            }
            continue;
        }

        let sub_header = translate_ref(alloc, r as usize);
        let sub_isindex = context_flag_from_header(sub_header);

        // List of row indices with common prefix up to this point, in sorted order.
        if !sub_isindex {
            int_col!(sub, alloc, r as usize);
            from_list_all_ins(this, upper_value.sd(), result, sub.raw(), column);
            continue;
        }

        // Recurse into sub-index;
        search_list.add_all_for_level(sub_header, string_offset + 4);
    }

    // sort the result and return a std::vector
    (*result).as_mut_slice().sort_unstable();
    drop(search_list);
    drop(lower_value);
    drop(upper_value);
}

// ---------------------------------------------------------------------------
// Prefix search
// ---------------------------------------------------------------------------

/// `std::set<int64_t>`: `_Rb_tree` with the header node at +8 and the node
/// count at +40; nodes are the 32-byte base followed by the value.
pub(super) mod int_set {
    use crate::abi::layout as L;
    use crate::cxx::operator_new;

    extern "C" {
        #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
        fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
        #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
        fn rb_increment(n: *mut u8) -> *mut u8;
        #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
        fn rb_decrement(n: *mut u8) -> *mut u8;
        #[link_name = "_ZdlPvm"]
        fn operator_delete(p: *mut u8, n: usize);
    }

    const HEADER: usize = 8;
    const NODE_PARENT: usize = 8;
    const NODE_LEFT: usize = 16;
    const NODE_RIGHT: usize = 24;
    const NODE_VALUE: usize = 32;
    const NODE_SIZE: usize = 40;
    const COUNT: usize = 40;
    pub(crate) const SET_SIZE: usize = 48;
    const _: () = assert!(L::RbNode_value == NODE_VALUE && L::RbTree_SIZE == SET_SIZE);

    #[inline]
    unsafe fn link(n: *mut u8, off: usize) -> *mut *mut u8 {
        n.add(off) as *mut *mut u8
    }
    #[inline]
    unsafe fn val(n: *mut u8) -> i64 {
        *(n.add(NODE_VALUE) as *const i64)
    }

    /// `std::set<int64_t>()` at `t`.
    pub(crate) unsafe fn init(t: *mut u8) {
        core::ptr::write_bytes(t, 0, SET_SIZE);
        let h = t.add(HEADER);
        *link(h, NODE_LEFT) = h;
        *link(h, NODE_RIGHT) = h;
    }

    pub(crate) unsafe fn len(t: *mut u8) -> usize {
        *(t.add(COUNT) as *const usize)
    }

    /// `insert(v)` / `emplace(v)`: `_M_get_insert_unique_pos` then a 40-byte
    /// node and `_Rb_tree_insert_and_rebalance`.
    pub(crate) unsafe fn insert(t: *mut u8, v: i64) {
        let h = t.add(HEADER);
        let mut x = *link(h, NODE_PARENT);
        let mut y = h;
        let mut comp = true;
        while !x.is_null() {
            y = x;
            comp = v < val(x);
            x = if comp { *link(x, NODE_LEFT) } else { *link(x, NODE_RIGHT) };
        }
        let mut j = y;
        if comp {
            if j == *link(h, NODE_LEFT) {
                return insert_node(t, y, v);
            }
            j = rb_decrement(j);
        }
        if val(j) < v {
            return insert_node(t, y, v);
        }
    }

    unsafe fn insert_node(t: *mut u8, p: *mut u8, v: i64) {
        let h = t.add(HEADER);
        let insert_left = p == h || v < val(p);
        let z = operator_new(NODE_SIZE);
        *(z.add(NODE_VALUE) as *mut i64) = v;
        rb_insert_and_rebalance(insert_left, z, p, h);
        *(t.add(COUNT) as *mut usize) += 1;
    }

    /// In-order values.
    pub(crate) unsafe fn for_each(t: *mut u8, mut f: impl FnMut(i64)) {
        let h = t.add(HEADER);
        let mut n = *link(h, NODE_LEFT);
        while n != h {
            f(val(n));
            n = rb_increment(n);
        }
    }

    pub(crate) unsafe fn begin(t: *mut u8) -> *mut u8 {
        *link(t.add(HEADER), NODE_LEFT)
    }
    pub(crate) unsafe fn end(t: *mut u8) -> *mut u8 {
        t.add(HEADER)
    }
    pub(crate) unsafe fn next(n: *mut u8) -> *mut u8 {
        rb_increment(n)
    }
    pub(crate) unsafe fn value(n: *mut u8) -> i64 {
        val(n)
    }

    /// `_M_erase(root)`: post-order delete of every node.
    unsafe fn erase(mut x: *mut u8) {
        while !x.is_null() {
            erase(*link(x, NODE_RIGHT));
            let y = *link(x, NODE_LEFT);
            operator_delete(x, NODE_SIZE);
            x = y;
        }
    }

    /// `~set()`
    pub(crate) unsafe fn destroy(t: *mut u8) {
        erase(*link(t.add(HEADER), NODE_PARENT));
    }

    /// A `std::set<int64_t>` local.
    pub(crate) struct LocalSet {
        buf: [u64; SET_SIZE / 8],
    }
    impl LocalSet {
        /// Not usable until `init` is called at its final address.
        pub(crate) fn uninit() -> Self {
            LocalSet { buf: [0; SET_SIZE / 8] }
        }
        pub(crate) fn ptr(&mut self) -> *mut u8 {
            self.buf.as_mut_ptr().cast()
        }
    }
    impl Drop for LocalSet {
        fn drop(&mut self) {
            unsafe { destroy(self.buf.as_mut_ptr().cast()) }
        }
    }
}

/// `static void get_all_keys_below(std::set<int64_t>& result, ref_type, Allocator&)`
unsafe fn get_all_keys_below(result: *mut u8, r: usize, alloc: *const u8) {
    let sub_header = translate_ref(alloc, r);
    let sub_isindex = context_flag_from_header(sub_header);

    if sub_isindex {
        local_array!(tree, alloc);
        tree.init_from_ref(r);
        let sz = tree.size();
        for n in 1..sz {
            let rot = tree.get(n);
            // Literal row index (tagged)
            if rot & 1 != 0 {
                int_set::insert(result, ((rot as u64) >> 1) as i64);
            } else {
                get_all_keys_below(result, rot as usize, alloc);
            }
        }
    } else {
        int_col!(tree, alloc, r);
        tree.for_all(|i| int_set::insert(result, i));
    }
}

/// `void IndexArray::_index_string_find_all_prefix(std::set<int64_t>&,
/// StringData, const char* header) const`
#[export_name = "_ZNK5realm10IndexArray29_index_string_find_all_prefixERSt3setIlSt4lessIlESaIlEENS_10StringDataEPKc"]
pub unsafe extern "C-unwind" fn index_string_find_all_prefix(this: *const u8, result: *mut u8, s: StringData, header: *const u8) {
    let alloc = alloc_of(ArrayPtr(this as *mut u8));
    let mut header = header;
    let mut stringoffset = 0usize;

    loop {
        let data = data_from_header(header);
        let width = width_from_header(header);

        // Create 4 byte lower and upper key
        let mut lower: i32 = 0;
        let mut i = 0usize;
        let mut n = s.size.wrapping_sub(stringoffset);
        let is_at_string_end = n <= 4;
        if !is_at_string_end {
            n = 4;
        }
        while i < n {
            lower = lower.wrapping_shl(8);
            // `str[...]` is a (signed) char
            lower = lower.wrapping_add(*s.data.add(stringoffset + i) as i8 as i32);
            i += 1;
        }
        let shift = ((4 - i) * 8) as u32;
        let mut upper = lower.wrapping_add(1);
        lower = lower.wrapping_shl(shift);
        upper = upper.wrapping_shl(shift);
        upper = upper.wrapping_sub(1);

        // Get index array
        let offsets_ref = get_direct(data, width, 0) as usize;

        // Find the position matching the key
        let offsets_header = translate_ref(alloc, offsets_ref);
        let offsets_data = data_from_header(offsets_header);
        let offsets_size = size_from_header(offsets_header);
        let mut pos = bound32(offsets_data, offsets_size, lower as i64, false);
        // If key is outside range, we know there can be no match
        if pos == offsets_size {
            return;
        }

        let mut pos_refs = pos + 1; // first entry in refs points to offsets

        if is_inner_from_header(header) {
            let mut done = false;
            while !done {
                // Recursively call with child node
                let child = translate_ref(alloc, get_direct(data, width, pos_refs) as usize);
                pos_refs += 1;
                index_string_find_all_prefix(this, result, s, child);

                // Check if current node is past end of key range or last node
                let key = get_direct32(offsets_data, pos);
                pos += 1;
                done = key > upper as i64 || pos == offsets_size;
            }
            return;
        }

        let end = bound32(offsets_data, offsets_size, upper as i64, true);

        if pos == end {
            // No match
            return;
        }

        if is_at_string_end {
            // now get all entries from start to end
            let mut ndx = pos_refs;
            while ndx <= end {
                let r = get_direct(data, width, ndx) as u64;
                // Literal row index (tagged)
                if r & 1 != 0 {
                    int_set::insert(result, (r >> 1) as i64);
                } else {
                    get_all_keys_below(result, r as usize, alloc);
                }
                ndx += 1;
            }
            return;
        }

        // When we are not at end of string then we are comparing against the whole key
        // and we can have at most one match
        header = translate_ref(alloc, get_direct(data, width, pos_refs) as usize);
        stringoffset += 4;
    }
}

// ---------------------------------------------------------------------------
// has_duplicate_values
// ---------------------------------------------------------------------------

/// `bool has_duplicate_values(const Array& node, const ClusterColumn&) noexcept`
pub(super) unsafe fn has_duplicate_values(node: ArrayPtr, target_col: &ClusterColumn) -> bool {
    let alloc = alloc_of(node);
    local_array!(child, alloc);
    let n = node.size();
    if array_is_inner(node) {
        // Inner node
        for i in 1..n {
            let r = node.get_as_ref(i);
            child.init_from_ref(r);
            if has_duplicate_values(child, target_col) {
                return true;
            }
        }
        return false;
    }

    // Leaf node
    for i in 1..n {
        let value = node.get(i);
        let is_single_row_index = value & 1 != 0;
        if is_single_row_index {
            continue;
        }

        let r = value as usize;
        child.init_from_ref(r);

        let is_subindex = child.get_context_flag();
        if is_subindex {
            if has_duplicate_values(child, target_col) {
                return true;
            }
            continue;
        }

        // Child is root of B+-tree of row indexes
        int_col!(sub, alloc, r);
        if sub.size() > 1 {
            let first_key = sub.get_inline(0);
            let last_key = sub.get_inline(sub.size() - 1);
            let first = value_of(target_col, first_key);
            let last = value_of(target_col, last_key);
            // Since the list is kept in sorted order, the first and
            // last values will be the same only if the whole list is
            // storing duplicate values.
            if mixed_eq(&first, &last) {
                return true;
            }
            // There may also be several short lists combined, so we need to
            // check each of these individually for duplicates.
            let mut it = cbegin(&sub);
            let it_end = cend(&sub);
            let slc: Slc = *target_col;
            while it.pos != it_end.pos {
                let it_data = value_of(target_col, deref(it));
                let next = find_end_of_unsorted(&slc, &it_data, sub.raw(), it);
                let count_of_value = next.pos.wrapping_sub(it.pos); // row index subtraction in `sub`
                if count_of_value > 1 {
                    return true;
                }
                it = next;
            }
        }
    }

    false
}


// ---------------------------------------------------------------------------
// StringIndex lookups (header-inline, emitted out of line for the vtable)
// ---------------------------------------------------------------------------

/// `ObjKey StringIndex::find_first(const Mixed&) const`
#[export_name = "_ZNK5realm11StringIndex10find_firstERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn si_find_first(this: *const StringIndex, value: *const Mixed) -> i64 {
    index_string_find_first((*this).arr, value, &(*this).col)
}

/// `void StringIndex::find_all(std::vector<ObjKey>&, Mixed, bool) const`
#[export_name = "_ZNK5realm11StringIndex8find_allERSt6vectorINS_6ObjKeyESaIS2_EENS_5MixedEb"]
pub unsafe extern "C-unwind" fn si_find_all(this: *const StringIndex, result: *mut CVec<i64>, value: Mixed, case_insensitive: i32) {
    index_string_find_all((*this).arr, result, &value, &(*this).col, case_insensitive as u8 as i32)
}

/// `FindRes StringIndex::find_all_no_copy(Mixed, InternalFindResult&) const`
#[export_name = "_ZNK5realm11StringIndex16find_all_no_copyENS_5MixedERNS_18InternalFindResultE"]
pub unsafe extern "C-unwind" fn si_find_all_no_copy(this: *const StringIndex, value: Mixed, result: *mut InternalFindResult) -> i32 {
    index_string_find_all_no_copy((*this).arr, &value, &(*this).col, result)
}

/// `size_t StringIndex::count(const Mixed&) const`
#[export_name = "_ZNK5realm11StringIndex5countERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn si_count(this: *const StringIndex, value: *const Mixed) -> usize {
    index_string_count((*this).arr, value, &(*this).col)
}
