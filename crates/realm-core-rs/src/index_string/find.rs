//! Lookups: `IndexArray::index_string*`, the `from_list*` helpers for lists
//! of object keys, the case-insensitive and prefix searches, and
//! `SortedListComparator`.

use core::mem::MaybeUninit;

use super::*;
use crate::libstdcxx::{LocalVec, StdString, StdVec};
use crate::rb_tree::{RbTree, TreeGuard};
use crate::unicode::case_map;

/// `FindRes`
#[repr(i32)]
#[derive(Clone, Copy, PartialEq)]
pub enum FindRes {
    NotFound,
    Single,
    Column,
}

// ---------------------------------------------------------------------------
// SortedListComparator, which is `{ const ClusterColumn m_column; }`
// ---------------------------------------------------------------------------

/// `find_start_of_unsorted`: the first key in the list whose object has `value`, or else the
/// first one with a greater value.
pub(super) fn find_start(column: &ClusterColumn, value: &Value, list: &KeyList) -> usize {
    let len = list.len();
    if len >= 2 {
        let first = column.value(list.get(0));
        if first == column.value(list.get(len - 1)) {
            return if value.compare(&first) <= 0 { 0 } else { len };
        }
    }

    let mut first_greater = len;
    for ndx in 0..len {
        match column.value(list.get(ndx)).compare(value) {
            0 => return ndx,
            1.. if first_greater == len => first_greater = ndx,
            _ => {}
        }
    }
    first_greater
}

/// `find_end_of_unsorted`: the first key from `begin` whose object does not have `value`.
pub(super) fn find_end(column: &ClusterColumn, value: &Value, list: &KeyList, begin: usize) -> usize {
    let len = list.len();
    // optimization: check the last element first
    if begin < len && column.value(list.get(len - 1)) == *value {
        return len;
    }
    (begin..len).find(|&ndx| *value != column.value(list.get(ndx))).unwrap_or(len)
}

/// The first key in the list whose object has `value`.
fn find_match(column: &ClusterColumn, value: &Value, list: &KeyList) -> Option<usize> {
    let start = find_start(column, value, list);
    (start != list.len() && column.value(list.get(start)) == *value).then_some(start)
}

/// `bool SortedListComparator::operator()(int64_t key_value, const Mixed& b)`
///
/// # Safety
/// `this` must be a column of an attached table, and `b` readable.
#[export_name = "_ZN5realm20SortedListComparatorclElRKNS_5MixedE"]
pub unsafe extern "C-unwind" fn slc_less_key_value(this: *mut ClusterColumn, key_value: i64, b: *const Mixed) -> bool {
    // SAFETY: same contract. The comparison puts null first.
    unsafe { (*this).value(key_value).compare(&Value::new(*b)) < 0 }
}

/// `bool SortedListComparator::operator()(const Mixed& a, int64_t key_value)`
///
/// # Safety
/// As for [`slc_less_key_value`].
#[export_name = "_ZN5realm20SortedListComparatorclERKNS_5MixedEl"]
pub unsafe extern "C-unwind" fn slc_less_value_key(this: *mut ClusterColumn, a: *const Mixed, key_value: i64) -> bool {
    // SAFETY: same contract. The comparison puts null first.
    unsafe { Value::new(*a).compare(&(*this).value(key_value)) < 0 }
}

/// `IntegerColumn::const_iterator SortedListComparator::find_start_of_unsorted(
/// const Mixed& value, const IntegerColumn& key_values) const`
///
/// # Safety
/// `this` must be a column of an attached table, `value` readable, and `key_values` an
/// attached tree with keys of its objects.
#[export_name = "_ZNK5realm20SortedListComparator22find_start_of_unsortedERKNS_5MixedERKNS_13IntegerColumnE"]
pub unsafe extern "C-unwind" fn find_start_of_unsorted(
    this: *const ClusterColumn,
    value: *const Mixed,
    key_values: *const u8,
) -> ColIter {
    // SAFETY: same contract.
    let (column, value, list) = unsafe { (&*this, Value::new(*value), KeyList::new(key_values)) };
    list.at(find_start(column, &value, &list)) // Throws
}

/// `IntegerColumn::const_iterator SortedListComparator::find_end_of_unsorted(
/// const Mixed& value, const IntegerColumn& key_values, const_iterator begin) const`
///
/// # Safety
/// As for [`find_start_of_unsorted`].
#[export_name = "_ZNK5realm20SortedListComparator20find_end_of_unsortedERKNS_5MixedERKNS_13IntegerColumnENS_21IntegerColumnIteratorE"]
pub unsafe extern "C-unwind" fn find_end_of_unsorted(
    this: *const ClusterColumn,
    value: *const Mixed,
    key_values: *const u8,
    begin: ColIter,
) -> ColIter {
    // SAFETY: same contract.
    let (column, value, list) = unsafe { (&*this, Value::new(*value), KeyList::new(key_values)) };
    list.at(find_end(column, &value, &list, begin.pos)) // Throws
}

// ---------------------------------------------------------------------------
// from_list<method>
// ---------------------------------------------------------------------------

/// `IndexMethod`. What the functions below return depends on it: the key, a `FindRes` or
/// the count.
#[derive(Clone, Copy)]
enum Method {
    FindFirst,
    FindAllNoCopy,
    Count,
}

impl Method {
    fn not_found(self) -> i64 {
        match self {
            Method::FindFirst => NULL_KEY,
            Method::FindAllNoCopy => FindRes::NotFound as i64,
            Method::Count => 0,
        }
    }
}

/// The result is `list[start..end]`.
fn found_range(result: &mut InternalFindResult, list: &KeyList, start: usize, end: usize) -> i64 {
    *result = InternalFindResult { payload: list.get_ref() as i64, start_ndx: start, end_ndx: end };
    FindRes::Column as i64
}

fn from_list(
    method: Method,
    value: &Value,
    result: &mut InternalFindResult,
    list: &KeyList,
    column: &ClusterColumn,
) -> i64 {
    let Some(start) = find_match(column, value, list) else { return method.not_found() };
    match method {
        Method::FindFirst => list.get(start),
        Method::Count => (find_end(column, value, list, start) - start) as i64,
        // Single result if there is no other entry
        Method::FindAllNoCopy if start == list.len() - 1 => {
            result.payload = list.get(start);
            FindRes::Single as i64
        }
        Method::FindAllNoCopy => found_range(result, list, start, find_end(column, value, list, start)),
    }
}

/// `from_list_full_word<method>(result_ref, key_values)`
fn from_list_full_word(method: Method, result: &mut InternalFindResult, list: &KeyList) -> i64 {
    match method {
        Method::FindFirst => list.get(0),
        Method::Count => list.len() as i64,
        Method::FindAllNoCopy => found_range(result, list, 0, list.len()),
    }
}

macro_rules! from_list_export {
    ($name:ident, $sym:literal, $method:expr) => {
        /// `int64_t IndexArray::from_list<method>(const Mixed&, InternalFindResult&,
        /// const IntegerColumn&, const ClusterColumn&) const`
        ///
        /// # Safety
        /// As for [`find_start_of_unsorted`]. `result` must be initialized.
        #[export_name = $sym]
        pub unsafe extern "C-unwind" fn $name(
            _this: *const u8,
            value: *const Mixed,
            result: *mut InternalFindResult,
            key_values: *const u8,
            column: *const ClusterColumn,
        ) -> i64 {
            // SAFETY: same contract.
            unsafe { from_list($method, &Value::new(*value), &mut *result, &KeyList::new(key_values), &*column) }
        }
    };
}
from_list_export!(
    from_list_find_first,
    "_ZNK5realm10IndexArray9from_listILNS_11IndexMethodE0EEElRKNS_5MixedERNS_18InternalFindResultERKNS_13IntegerColumnERKNS_13ClusterColumnE",
    Method::FindFirst
);
from_list_export!(
    from_list_find_all_nocopy,
    "_ZNK5realm10IndexArray9from_listILNS_11IndexMethodE1EEElRKNS_5MixedERNS_18InternalFindResultERKNS_13IntegerColumnERKNS_13ClusterColumnE",
    Method::FindAllNoCopy
);
from_list_export!(
    from_list_count,
    "_ZNK5realm10IndexArray9from_listILNS_11IndexMethodE3EEElRKNS_5MixedERNS_18InternalFindResultERKNS_13IntegerColumnERKNS_13ClusterColumnE",
    Method::Count
);

// ---------------------------------------------------------------------------
// index_string<method>
// ---------------------------------------------------------------------------

/// The entry for a value.
struct Found<'a> {
    entry: Entry<'a>,
    /// The key of the last part of the value, and where that is in the value.
    key: i32,
    offset: usize,
}

/// Looks up a key in `node` and its children. Returns the entry in the leaf.
///
/// # Safety
/// `node` must be a node of an index in `alloc`, which must not change during `'a`.
unsafe fn find_in_level<'a>(alloc: *const u8, mut node: Node<'a>, key: i32) -> Option<Entry<'a>> {
    loop {
        // SAFETY: same contract.
        let keys = unsafe { node.keys(alloc) };
        let pos = keys.partition_point(|k| k < i64::from(key));
        // If key is outside range, we know there can be no match
        if pos == keys.len() {
            return None;
        }
        let slot = node.elements.get(pos + 1); // first entry in refs points to offsets
        if !node.is_inner() {
            // SAFETY: same contract. This is a leaf.
            return (keys.get(pos) == i64::from(key)).then(|| unsafe { Entry::new(alloc, slot) });
        }
        // SAFETY: same contract. The elements of an inner node are refs.
        node = unsafe { Node::from_ref(alloc, slot as usize) };
    }
}

/// Looks up the parts of a value, from one index to the next. The entry is an object or a list.
///
/// # Safety
/// As for [`find_in_level`].
unsafe fn find_entry<'a>(alloc: *const u8, mut node: Node<'a>, index_data: Option<&[u8]>) -> Option<Found<'a>> {
    let mut offset = 0;
    loop {
        // If the offset exceeds the string length, the key will be 0
        let key = create_key(index_data, offset);
        // SAFETY: same contract.
        match unsafe { find_in_level(alloc, node, key) }? {
            Entry::Index(index) => {
                node = index;
                offset += S_INDEX_KEY_LENGTH;
            }
            entry => return Some(Found { entry, key, offset }),
        }
    }
}

/// `int64_t IndexArray::index_string<method>(const Mixed&, InternalFindResult&,
/// const ClusterColumn&) const`
///
/// # Safety
/// `array` must have a node of an index over `column`.
unsafe fn index_string(
    method: Method,
    array: ArrayPtr,
    value: &Value,
    result: &mut InternalFindResult,
    column: &ClusterColumn,
) -> i64 {
    let mut buffer = [0; 16];
    let index_data = value.index_data(&mut buffer);
    // SAFETY: same contract. The list is attached, and stays in place.
    unsafe {
        let alloc = array.alloc_ptr();
        let Some(found) = find_entry(alloc, Node::at(array.header()), index_data) else { return method.not_found() };
        match found.entry {
            Entry::Object(key) => {
                let actual = if column.full_word {
                    Value::from_string(reconstruct_string(found.offset, found.key, index_data))
                } else {
                    column.value(key)
                };
                if actual != *value {
                    return method.not_found();
                }
                result.payload = key;
                match method {
                    Method::FindFirst => key,
                    Method::FindAllNoCopy => FindRes::Single as i64,
                    Method::Count => 1,
                }
            }
            // List of row indices with common prefix up to this point, in sorted order.
            Entry::List(r) => {
                int_col!(list, alloc, r);
                let list = KeyList::new(list.raw());
                if column.full_word {
                    from_list_full_word(method, result, &list)
                } else {
                    from_list(method, value, result, &list, column)
                }
            }
            Entry::Index(..) => unreachable!(),
        }
    }
}

/// `ObjKey IndexArray::index_string_find_first(const Mixed&, const ClusterColumn&) const`
///
/// # Safety
/// `this` must have a node of an index over `column`, and `value` must be readable.
#[export_name = "_ZNK5realm10IndexArray23index_string_find_firstERKNS_5MixedERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_find_first(
    this: *mut u8,
    value: *const Mixed,
    column: *const ClusterColumn,
) -> i64 {
    let mut unused = InternalFindResult::default();
    // SAFETY: same contract.
    unsafe { index_string(Method::FindFirst, ArrayPtr(this), &Value::new(*value), &mut unused, &*column) }
}

/// `FindRes IndexArray::index_string_find_all_no_copy(const Mixed&, const
/// ClusterColumn&, InternalFindResult&) const`
///
/// # Safety
/// As for [`index_string_find_first`]. `result` must be initialized.
#[export_name = "_ZNK5realm10IndexArray29index_string_find_all_no_copyERKNS_5MixedERKNS_13ClusterColumnERNS_18InternalFindResultE"]
pub unsafe extern "C-unwind" fn index_string_find_all_no_copy(
    this: *mut u8,
    value: *const Mixed,
    column: *const ClusterColumn,
    result: *mut InternalFindResult,
) -> FindRes {
    // SAFETY: same contract.
    let found =
        unsafe { index_string(Method::FindAllNoCopy, ArrayPtr(this), &Value::new(*value), &mut *result, &*column) };
    match found {
        0 => FindRes::NotFound,
        1 => FindRes::Single,
        _ => FindRes::Column,
    }
}

/// `size_t IndexArray::index_string_count(const Mixed&, const ClusterColumn&) const`
///
/// # Safety
/// As for [`index_string_find_first`].
#[export_name = "_ZNK5realm10IndexArray18index_string_countERKNS_5MixedERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_count(
    this: *mut u8,
    value: *const Mixed,
    column: *const ClusterColumn,
) -> usize {
    let mut unused = InternalFindResult::default();
    // SAFETY: same contract.
    unsafe { index_string(Method::Count, ArrayPtr(this), &Value::new(*value), &mut unused, &*column) as usize }
}

/// `void IndexArray::index_string_find_all(std::vector<ObjKey>&, const Mixed&,
/// const ClusterColumn&, bool case_insensitive) const`
///
/// # Safety
/// As for [`index_string_find_first`]. `result` must be constructed.
#[export_name = "_ZNK5realm10IndexArray21index_string_find_allERSt6vectorINS_6ObjKeyESaIS2_EERKNS_5MixedERKNS_13ClusterColumnEb"]
pub unsafe extern "C-unwind" fn index_string_find_all(
    this: *mut u8,
    result: *mut StdVec<i64>,
    value: *const Mixed,
    column: *const ClusterColumn,
    case_insensitive: i32,
) {
    // SAFETY: same contract.
    unsafe {
        let string = Value::new(*value);
        if case_insensitive as u8 != 0 && string.is_string() {
            index_string_all_ins(this, string_data(string.string()), result, column); // Throws
        } else {
            index_string_all(this, value, result, column); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// from_list_all / index_string_all
// ---------------------------------------------------------------------------

/// `from_list_all`: appends the keys in `list` whose object has `value`.
fn push_matches(value: &Value, result: &mut StdVec<i64>, list: &KeyList, column: &ClusterColumn) {
    if column.full_word {
        result.reserve(list.len()); // Throws
        list.iter().for_each(|key| result.push(key));
        return;
    }
    if let Some(start) = find_match(column, value, list) {
        let end = find_end(column, value, list, start);
        result.reserve(result.len() + (end - start)); // Throws
        (start..end).for_each(|ndx| result.push(list.get(ndx)));
    }
}

/// `void IndexArray::from_list_all(const Mixed&, std::vector<ObjKey>&, const
/// IntegerColumn& rows, const ClusterColumn&) const`
///
/// # Safety
/// As for [`find_start_of_unsorted`]. `result` must be constructed.
#[export_name = "_ZNK5realm10IndexArray13from_list_allERKNS_5MixedERSt6vectorINS_6ObjKeyESaIS5_EERKNS_13IntegerColumnERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn from_list_all(
    _this: *const u8,
    value: *const Mixed,
    result: *mut StdVec<i64>,
    rows: *const u8,
    column: *const ClusterColumn,
) {
    // SAFETY: same contract.
    unsafe { push_matches(&Value::new(*value), &mut *result, &KeyList::new(rows), &*column) } // Throws
}

/// `void IndexArray::index_string_all(const Mixed&, std::vector<ObjKey>&,
/// const ClusterColumn&) const`
///
/// # Safety
/// As for [`index_string_find_all`].
#[export_name = "_ZNK5realm10IndexArray16index_string_allERKNS_5MixedERSt6vectorINS_6ObjKeyESaIS5_EERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_all(
    this: *mut u8,
    value: *const Mixed,
    result: *mut StdVec<i64>,
    column: *const ClusterColumn,
) {
    let array = ArrayPtr(this);
    let mut buffer = [0; 16];
    // SAFETY: same contract. The list is attached, and stays in place.
    unsafe {
        let (value, result, column) = (Value::new(*value), &mut *result, &*column);
        let alloc = array.alloc_ptr();
        match find_entry(alloc, Node::at(array.header()), value.index_data(&mut buffer)).map(|found| found.entry) {
            Some(Entry::Object(key)) if column.full_word || column.value(key) == value => result.push(key), // Throws
            // List of row indices with common prefix up to this point, in sorted order.
            Some(Entry::List(r)) => {
                int_col!(list, alloc, r);
                push_matches(&value, result, &KeyList::new(list.raw()), column); // Throws
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Case-insensitive search
// ---------------------------------------------------------------------------

/// The members of a `util::Optional<std::string>`.
#[repr(C)]
struct OptionalRepr {
    string: MaybeUninit<StdString>,
    engaged: bool,
}
const _: () = assert!(size_of::<OptionalRepr>() == L::OptionalStdString_SIZE);
const _: () = assert!(offset_of!(OptionalRepr, engaged) == L::OptionalStdString_engaged);

type OptionalStorage = MaybeUninit<OptionalRepr>;

/// A `util::Optional<std::string>`, destroyed when this is dropped. It stays in the storage
/// that it was built in.
struct OptionalString<'a>(&'a mut OptionalRepr);

impl<'a> OptionalString<'a> {
    /// `case_map(string, upper)`: no string if that is not valid UTF-8.
    fn case_map(storage: &'a mut OptionalStorage, string: Option<&[u8]>, upper: bool) -> Self {
        // SAFETY: the function builds the optional in the storage, and the string is readable.
        unsafe {
            case_map(storage.as_mut_ptr().cast(), string_data(string), i32::from(upper)); // Throws
            OptionalString(storage.assume_init_mut())
        }
    }

    fn copy(storage: &'a mut OptionalStorage, src: &OptionalString) -> Self {
        let copy = storage.write(OptionalRepr { string: MaybeUninit::uninit(), engaged: false });
        if let Some(bytes) = src.as_bytes() {
            // SAFETY: the storage is writable, and borrowed for as long as the string is used.
            unsafe { StdString::construct_from(copy.string.as_mut_ptr(), bytes) }; // Throws
            copy.engaged = true;
        }
        OptionalString(copy)
    }

    fn as_bytes(&self) -> Option<&[u8]> {
        // SAFETY: there is a string if the optional is engaged.
        self.0.engaged.then(|| unsafe { self.0.string.assume_init_ref() }.as_bytes())
    }
}

impl Drop for OptionalString<'_> {
    fn drop(&mut self) {
        if self.0.engaged {
            // SAFETY: the string is constructed, and not used again.
            unsafe { StdString::destroy(self.0.string.as_mut_ptr()) }
        }
    }
}

/// `case_map(string, true) == upper_value`
fn upper_equals(string: Option<&[u8]>, upper_value: Option<&[u8]>) -> bool {
    let mut storage = MaybeUninit::uninit();
    let upper = OptionalString::case_map(&mut storage, string, true); // Throws
    upper.as_bytes().is_some() && upper.as_bytes() == upper_value
}

/// `from_list_all_ins`: appends the keys in `list` whose object has a string that is
/// `upper_value` in upper case.
fn push_matches_ins(upper_value: Option<&[u8]>, result: &mut StdVec<i64>, list: &KeyList, column: &ClusterColumn) {
    let has_match = |value: Value| value.is_string() && upper_equals(value.string(), upper_value);
    // optimization for the most common case, where all the strings under a given subindex are equal
    let first = column.value(list.get(0));
    if first == column.value(list.get(list.len() - 1)) {
        if has_match(first) {
            result.reserve(result.len() + list.len()); // Throws
            list.iter().for_each(|key| result.push(key));
        }
        return;
    }

    // special case for very long strings, where they might have a common prefix and end up in the
    // same subindex column, but still not be identical
    for key in list.iter() {
        if has_match(column.value(key)) {
            result.push(key); // Throws
        }
    }
}

/// `void IndexArray::from_list_all_ins(StringData upper_value,
/// std::vector<ObjKey>&, const IntegerColumn& rows, const ClusterColumn&) const`
///
/// # Safety
/// As for [`from_list_all`]. `upper_value` must be readable, and `rows` not empty.
#[export_name = "_ZNK5realm10IndexArray17from_list_all_insENS_10StringDataERSt6vectorINS_6ObjKeyESaIS3_EERKNS_13IntegerColumnERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn from_list_all_ins(
    _this: *const u8,
    upper_value: StringData,
    result: *mut StdVec<i64>,
    rows: *const u8,
    column: *const ClusterColumn,
) {
    // SAFETY: same contract.
    unsafe { push_matches_ins(upper_value.as_bytes(), &mut *result, &KeyList::new(rows), &*column) } // Throws
}

/// `SearchList::Item`: a node to look in, and for what.
#[derive(Clone, Copy)]
struct Item<'a> {
    node: &'a Header,
    string_offset: usize,
    key: i32,
}
const _: () = assert!(size_of::<Item>() == 24);

/// `SearchList::num_permutations`
const NUM_PERMUTATIONS: usize = 1 << 4;

/// `generate_key(upper, lower, permutation)`: the bytes of `lower` where the permutation has
/// a bit, else those of `upper`. The lowest bit is for the lowest byte.
fn generate_key(upper: i32, lower: i32, permutation: usize) -> i32 {
    let (upper, lower) = (upper.to_le_bytes(), lower.to_le_bytes());
    i32::from_le_bytes(core::array::from_fn(|i| if permutation >> i & 1 != 0 { lower[i] } else { upper[i] }))
}

/// `struct SearchList` (anonymous namespace). The C++ declares `m_items`,
/// `m_upper_value`, `m_lower_value`, `m_keys_seen` and destroys them in
/// reverse; Rust drops fields in declaration order, so they are listed
/// reversed here.
struct SearchList<'s, 'a> {
    keys_seen: LocalVec<i32>,
    lower_value: OptionalString<'s>,
    upper_value: OptionalString<'s>,
    items: LocalVec<Item<'a>>,
}

impl<'a> SearchList<'_, 'a> {
    /// Adds the keys for all the ways to write the next part of the value.
    fn add_all_for_level(&mut self, node: &'a Header, string_offset: usize) {
        self.keys_seen.0.clear();
        let upper_key = create_key(self.upper_value.as_bytes(), string_offset);
        let lower_key = create_key(self.lower_value.as_bytes(), string_offset);
        for permutation in 0..NUM_PERMUTATIONS {
            let key = generate_key(upper_key, lower_key, permutation);
            if !self.keys_seen.contains(&key) {
                self.keys_seen.push(key); // Throws
                self.items.push(Item { node, string_offset, key }); // Throws
            }
        }
    }
}

/// `void IndexArray::index_string_all_ins(StringData, std::vector<ObjKey>&,
/// const ClusterColumn&) const`
///
/// # Safety
/// As for [`index_string_find_all`].
#[export_name = "_ZNK5realm10IndexArray20index_string_all_insENS_10StringDataERSt6vectorINS_6ObjKeyESaIS3_EERKNS_13ClusterColumnE"]
pub unsafe extern "C-unwind" fn index_string_all_ins(
    this: *mut u8,
    value: StringData,
    result: *mut StdVec<i64>,
    column: *const ClusterColumn,
) {
    let array = ArrayPtr(this);
    // SAFETY: same contract. The nodes do not change here.
    let (value, result, column, alloc, top) = unsafe {
        (value.as_bytes(), &mut *result, &*column, array.alloc_ptr(), Node::at(array.header()))
    };

    let mut storage: [OptionalStorage; 4] = [const { MaybeUninit::uninit() }; 4];
    let [upper, lower, upper_copy, lower_copy] = &mut storage;
    let upper_value = OptionalString::case_map(upper, value, true); // Throws
    let lower_value = OptionalString::case_map(lower, value, false); // Throws

    // SearchList search_list(upper_value, lower_value);
    let mut search_list = {
        let items = LocalVec::new();
        let upper_value = OptionalString::copy(upper_copy, &upper_value); // Throws
        let lower_value = OptionalString::copy(lower_copy, &lower_value); // Throws
        let mut keys_seen = LocalVec::new();
        keys_seen.0.reserve(NUM_PERMUTATIONS); // Throws
        SearchList { keys_seen, lower_value, upper_value, items }
    };
    search_list.add_all_for_level(top.header, 0); // Throws

    while let Some(Item { node, string_offset, key }) = search_list.items.pop() {
        // SAFETY: the item has a node of the index.
        match unsafe { find_in_level(alloc, Node::at((&raw const *node).cast()), key) } {
            Some(Entry::Object(key)) => {
                // The buffer is needed when for when this is an integer index.
                let mut buffer = [0; 16];
                let value = column.value(key);
                let mut storage = MaybeUninit::uninit();
                let upper = OptionalString::case_map(&mut storage, value.index_data(&mut buffer), true); // Throws
                if upper.as_bytes() == upper_value.as_bytes() {
                    result.push(key); // Throws
                }
            }
            // List of row indices with common prefix up to this point, in sorted order.
            // SAFETY: the list is attached, and stays in place.
            Some(Entry::List(r)) => unsafe {
                int_col!(list, alloc, r);
                push_matches_ins(upper_value.as_bytes(), result, &KeyList::new(list.raw()), column); // Throws
            },
            Some(Entry::Index(index)) => {
                search_list.add_all_for_level(index.header, string_offset + S_INDEX_KEY_LENGTH); // Throws
            }
            None => {}
        }
    }

    // sort the result and return a std::vector
    result.as_mut_slice().sort_unstable();
}

// ---------------------------------------------------------------------------
// Prefix search
// ---------------------------------------------------------------------------

/// `std::set<int64_t>`
pub(super) type KeySet = RbTree<i64>;

/// `insert(key)`
///
/// # Safety
/// `set` must be constructed.
unsafe fn insert_key(set: *mut KeySet, key: i64) {
    // SAFETY: same contract. The value has no destructor.
    unsafe { KeySet::emplace(set, |other| other.cmp(&key), |new| new.write(key)) }; // Throws
}

/// A `std::set<int64_t>` that is destroyed when dropped.
///
/// # Safety
/// As for [`TreeGuard::new`].
pub(super) unsafe fn local_key_set(storage: &mut MaybeUninit<KeySet>) -> TreeGuard<i64> {
    // SAFETY: same contract. The values have no destructor.
    unsafe { TreeGuard::new(storage.as_mut_ptr(), |_| {}) }
}

/// Adds all the keys under an entry, as `get_all_keys_below(result, ref, alloc)` does.
///
/// # Safety
/// `result` must be constructed, and `slot` an element of a leaf of an index in `alloc`.
unsafe fn insert_all_below(alloc: *const u8, result: *mut KeySet, slot: i64) {
    // SAFETY: same contract. The list is attached, and stays in place.
    unsafe {
        match Entry::new(alloc, slot) {
            Entry::Object(key) => insert_key(result, key), // Throws
            Entry::Index(index) => {
                for slot in index.elements.iter().skip(1) {
                    insert_all_below(alloc, result, slot); // Throws
                }
            }
            Entry::List(r) => {
                int_col!(list, alloc, r);
                list.for_all(|key| insert_key(result, key)); // Throws
            }
        }
    }
}

/// The lowest and the highest key for a string that has the part of `prefix` from `offset`.
/// The bytes are signed.
fn prefix_range(prefix: &[u8], offset: usize) -> (i32, i32) {
    let part = &prefix[offset..prefix.len().min(offset + S_INDEX_KEY_LENGTH)];
    let lower = part.iter().fold(0i32, |key, &c| (key << 8).wrapping_add(i32::from(c as i8)));
    // An empty part has a shift by 32, which does nothing.
    let shift = (S_INDEX_KEY_LENGTH - part.len()) as u32 * 8;
    (lower.wrapping_shl(shift), lower.wrapping_add(1).wrapping_shl(shift).wrapping_sub(1))
}

/// # Safety
/// `node` must be a node of an index in `alloc`, and `result` constructed.
unsafe fn find_prefix(alloc: *const u8, result: *mut KeySet, prefix: &[u8], mut node: Node) {
    let mut offset = 0;
    loop {
        // Create 4 byte lower and upper key
        let (lower, upper) = prefix_range(prefix, offset);
        let (lower, upper) = (i64::from(lower), i64::from(upper));

        // SAFETY: same contract.
        let keys = unsafe { node.keys(alloc) };
        let start = keys.partition_point(|key| key < lower);
        // If key is outside range, we know there can be no match
        if start == keys.len() {
            return;
        }

        if node.is_inner() {
            // Go on to the node that is past the end of the key range, or the last node
            for pos in start..keys.len() {
                // SAFETY: same contract. The elements of an inner node are refs.
                unsafe {
                    let child = Node::from_ref(alloc, node.elements.get(pos + 1) as usize);
                    find_prefix(alloc, result, prefix, child); // Throws
                }
                if keys.get(pos) > upper {
                    break;
                }
            }
            return;
        }

        let end = keys.partition_point(|key| key <= upper);
        if start == end {
            return;
        }

        if prefix.len() - offset <= S_INDEX_KEY_LENGTH {
            // now get all entries from start to end
            for pos in start..end {
                // SAFETY: same contract. This is a leaf.
                unsafe { insert_all_below(alloc, result, node.elements.get(pos + 1)) }; // Throws
            }
            return;
        }

        // When we are not at end of string then we are comparing against the whole key
        // and we can have at most one match
        // SAFETY: same contract. The strings are longer, so there is an index for the rest.
        node = unsafe { Node::from_ref(alloc, node.elements.get(start + 1) as usize) };
        offset += S_INDEX_KEY_LENGTH;
    }
}

/// `void IndexArray::_index_string_find_all_prefix(std::set<int64_t>&,
/// StringData, const char* header) const`
///
/// # Safety
/// `this` must be attached, and `header` that of a node of an index in its allocator.
/// `result` must be constructed, and `prefix` readable.
#[export_name = "_ZNK5realm10IndexArray29_index_string_find_all_prefixERSt3setIlSt4lessIlESaIlEENS_10StringDataEPKc"]
pub unsafe extern "C-unwind" fn index_string_find_all_prefix(
    this: *const u8,
    result: *mut RbTree<i64>,
    prefix: StringData,
    header: *const u8,
) {
    // SAFETY: same contract.
    unsafe {
        let alloc = ArrayPtr(this.cast_mut()).alloc_ptr();
        find_prefix(alloc, result, prefix.as_bytes().unwrap_or_default(), Node::at(header)); // Throws
    }
}

// ---------------------------------------------------------------------------
// has_duplicate_values
// ---------------------------------------------------------------------------

/// `bool has_duplicate_values(const Array& node, const ClusterColumn&) noexcept`
///
/// # Safety
/// `node` must be a node of an index over `column` in `alloc`, which does not change.
pub(super) unsafe fn has_duplicate_values(node: Node, alloc: *const u8, column: &ClusterColumn) -> bool {
    node.elements.iter().skip(1).any(|slot| {
        // SAFETY: same contract. The elements of an inner node are refs. The list is attached,
        // and stays in place.
        unsafe {
            if node.is_inner() {
                return has_duplicate_values(Node::from_ref(alloc, slot as usize), alloc, column);
            }
            match Entry::new(alloc, slot) {
                Entry::Object(_) => false,
                Entry::Index(index) => has_duplicate_values(index, alloc, column),
                Entry::List(r) => {
                    int_col!(list, alloc, r);
                    list_has_duplicates(&KeyList::new(list.raw()), column)
                }
            }
        }
    })
}

fn list_has_duplicates(list: &KeyList, column: &ClusterColumn) -> bool {
    let len = list.len();
    if len <= 1 {
        return false;
    }
    // Since the list is kept in sorted order, the first and
    // last values will be the same only if the whole list is
    // storing duplicate values.
    if column.value(list.get(0)) == column.value(list.get(len - 1)) {
        return true;
    }
    // There may also be several short lists combined, so we need to
    // check each of these individually for duplicates.
    let mut pos = 0;
    while pos < len {
        let next = find_end(column, &column.value(list.get(pos)), list, pos);
        if next - pos > 1 {
            return true;
        }
        pos = next;
    }
    false
}

// ---------------------------------------------------------------------------
// StringIndex lookups (header-inline, emitted out of line for the vtable)
// ---------------------------------------------------------------------------

/// `ObjKey StringIndex::find_first(const Mixed&) const`
///
/// # Safety
/// `this` must be attached, and `value` readable.
#[export_name = "_ZNK5realm11StringIndex10find_firstERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn si_find_first(this: *const StringIndex, value: *const Mixed) -> i64 {
    // SAFETY: same contract.
    unsafe { index_string_find_first((*this).array.0, value, &(*this).column) }
}

/// `void StringIndex::find_all(std::vector<ObjKey>&, Mixed, bool) const`
///
/// # Safety
/// As for [`si_find_first`]. `result` must be constructed.
#[export_name = "_ZNK5realm11StringIndex8find_allERSt6vectorINS_6ObjKeyESaIS2_EENS_5MixedEb"]
pub unsafe extern "C-unwind" fn si_find_all(
    this: *const StringIndex,
    result: *mut StdVec<i64>,
    value: Mixed,
    case_insensitive: i32,
) {
    // SAFETY: same contract.
    unsafe { index_string_find_all((*this).array.0, result, &value, &(*this).column, case_insensitive) }
}

/// `FindRes StringIndex::find_all_no_copy(Mixed, InternalFindResult&) const`
///
/// # Safety
/// As for [`si_find_first`]. `result` must be initialized.
#[export_name = "_ZNK5realm11StringIndex16find_all_no_copyENS_5MixedERNS_18InternalFindResultE"]
pub unsafe extern "C-unwind" fn si_find_all_no_copy(
    this: *const StringIndex,
    value: Mixed,
    result: *mut InternalFindResult,
) -> FindRes {
    // SAFETY: same contract.
    unsafe { index_string_find_all_no_copy((*this).array.0, &value, &(*this).column, result) }
}

/// `size_t StringIndex::count(const Mixed&) const`
///
/// # Safety
/// As for [`si_find_first`].
#[export_name = "_ZNK5realm11StringIndex5countERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn si_count(this: *const StringIndex, value: *const Mixed) -> usize {
    // SAFETY: same contract.
    unsafe { index_string_count((*this).array.0, value, &(*this).column) }
}
