//! `realm/sort_descriptor.cpp`: the SORT, DISTINCT and LIMIT descriptors, the `DescriptorOrdering`
//! that holds them, and the `Sorter` that orders the keys of a view by them.
//!
//! No C++ code reads these any more, so they are ordinary Rust types: a descriptor is an enum, its
//! columns are vectors of [`ColumnKey`], and an ordering keeps its descriptors in a locked `Vec`. The
//! ordering of a `Query` is shared as in C++ (`util::bind_ptr`): it is boxed and counts its owners.
//!
//! The order of a sort does not depend on the algorithm: the `Sorter` compares the index in the
//! view last, so no two pairs are equal. `std::sort` of libstdc++ ([`crate::std_sort`]) is used
//! anyway, so that the comparisons, and the objects that they read, are those of C++.
//!
//! [`cxx`] keeps the `ExtendedColumnKey` of C++ layout that the link chains of the parser and the
//! `LinkMap` of query expressions still use.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub(crate) mod cxx;

pub(crate) use cxx::{bv_push_back, eck_get_description_state, throw_length_error, veck_realloc_insert};

use core::cell::RefCell;
use core::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::col_key::{ATTR_COLLECTION, ATTR_DICTIONARY, ATTR_LIST};
use crate::dictionary::Dictionary;
use crate::error_codes::code::InvalidSortDescriptor;
use crate::group::Group;
use crate::libstdcxx::VecCell;
use crate::obj::Obj;
use crate::table::{Table, TableVersion, TableVersions};
use crate::throw::{throw, Class};
use crate::types::{Mixed, TableRef};

/// `ObjKey()`
const NULL_KEY: i64 = -1;
const COL_TYPE_LINK: i32 = 12;

fn col_type(col: i64) -> i32 {
    crate::col_key::col_type(col)
}

fn has_attr(col: i64, attr: u32) -> bool {
    crate::col_key::col_attrs(col) & attr != 0
}

/// `ObjKey::is_unresolved()`
fn is_unresolved(key: i64) -> bool {
    key <= -2
}

/// `DescriptorType`
pub(crate) const DESCRIPTOR_TYPE_SORT: i32 = 0;
pub(crate) const DESCRIPTOR_TYPE_DISTINCT: i32 = 1;
pub(crate) const DESCRIPTOR_TYPE_LIMIT: i32 = 2;

// --- ExtendedColumnKey ------------------------------------------------------------------------

/// `ExtendedColumnKey`: a column, and for a dictionary the key of the value to use.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ColumnKey {
    pub(crate) col: i64,
    /// The key of `m_index`, if it is set. A descriptor has no other kind of index.
    pub(crate) key: Option<Box<[u8]>>,
}

/// One column, or a chain of links to it.
pub(crate) type ColumnPath = Vec<ColumnKey>;

impl ColumnKey {
    pub(crate) fn new(col: i64) -> Self {
        ColumnKey { col, key: None }
    }

    /// `get_target_table(table)`: the table that the column links to, or the null ref.
    fn target_table(&self, table: &Table) -> TableRef {
        if col_type(self.col) == COL_TYPE_LINK {
            crate::table::columns::get_link_target(table, self.col)
        } else {
            TableRef::NULL
        }
    }

    /// `get_description(table)`
    fn description(&self, table: &Table, out: &mut Vec<u8>) {
        // SAFETY: the name is in the spec of the live table, which outlives this call.
        out.extend_from_slice(unsafe { table.column_name(self.col).as_bytes() }.unwrap_or_default());
        if let Some(key) = &self.key {
            // util::format("[%1]", util::serializer::print_value(m_index)): `'key'` in brackets.
            out.extend_from_slice(b"['");
            out.extend_from_slice(key);
            out.extend_from_slice(b"']");
        }
    }

    /// `is_collection()`
    fn is_collection(&self) -> bool {
        has_attr(self.col, ATTR_COLLECTION) && self.key.is_none()
    }

    /// `obj.get_dictionary(col).try_get(key)`
    fn dictionary_value(&self, obj: &Obj, key: &[u8]) -> Option<Mixed> {
        // SAFETY: the object is valid, and the key outlives the lookup.
        unsafe { Dictionary::with_updated_owner(obj, self.col, |dictionary| dictionary.try_get(&Mixed::from_text(key))) }
    }

    /// `get_link_target(obj)`
    fn link_target(&self, obj: &Obj) -> i64 {
        match &self.key {
            None => obj.link_key(self.col), // Throws
            Some(key) if has_attr(self.col, ATTR_DICTIONARY) => match self.dictionary_value(obj, key) {
                Some(value) if value.m_type == crate::abi::layout::Mixed_TYPE_TYPEDLINK => value.link().key,
                _ => NULL_KEY,
            },
            Some(_) => NULL_KEY,
        }
    }

    /// `get_value(obj)`
    fn value(&self, obj: &Obj) -> Mixed {
        match &self.key {
            None => obj.value(self.col), // Throws
            Some(key) if has_attr(self.col, ATTR_DICTIONARY) => self.dictionary_value(obj, key).unwrap_or(Mixed::NULL),
            Some(_) => Mixed::NULL,
        }
    }
}

/// The description of a list of column paths, as `SORT(...)` and `DISTINCT(...)` write it.
fn describe_columns(columns: &[ColumnPath], table: &Table, ascending: Option<&[bool]>, out: &mut Vec<u8>) {
    for (ndx, path) in columns.iter().enumerate() {
        let mut current = table.new_ref();
        for (step, column) in path.iter().enumerate() {
            // SAFETY: the table of each step is alive, as in C++, which uses `unchecked_ptr()`.
            let table = unsafe { Table::from_ptr(current.table) };
            column.description(table, out);
            if step + 1 < path.len() {
                out.push(b'.');
                current = column.target_table(table);
            }
        }
        if let Some(ascending) = ascending {
            out.push(b' ');
            match ascending.get(ndx) {
                Some(true) => out.extend_from_slice(b"ASC"),
                Some(false) => out.extend_from_slice(b"DESC"),
                None => {}
            }
        }
        if ndx + 1 < columns.len() {
            out.extend_from_slice(b", ");
        }
    }
    out.push(b')');
}

// --- Descriptors ------------------------------------------------------------------------------

/// `BaseDescriptor` and its subclasses.
#[derive(Clone)]
pub(crate) enum Descriptor {
    /// `SortDescriptor`: the columns, each with its direction.
    Sort { columns: Vec<ColumnPath>, ascending: Vec<bool> },
    /// `DistinctDescriptor`
    Distinct { columns: Vec<ColumnPath> },
    /// `LimitDescriptor`
    Limit(usize),
}

impl Descriptor {
    /// `SortDescriptor(columns, ascending)`: all ascending if no directions are given.
    pub(crate) fn sort(columns: Vec<ColumnPath>, mut ascending: Vec<bool>) -> Self {
        assert!(ascending.is_empty() || ascending.len() == columns.len());
        if ascending.is_empty() {
            ascending.resize(columns.len(), true);
        }
        Descriptor::Sort { columns, ascending }
    }

    /// `get_type()`
    pub(crate) fn kind(&self) -> i32 {
        match self {
            Descriptor::Sort { .. } => DESCRIPTOR_TYPE_SORT,
            Descriptor::Distinct { .. } => DESCRIPTOR_TYPE_DISTINCT,
            Descriptor::Limit(_) => DESCRIPTOR_TYPE_LIMIT,
        }
    }

    /// `is_valid()`
    fn is_valid(&self) -> bool {
        match self {
            Descriptor::Sort { columns, .. } | Descriptor::Distinct { columns } => !columns.is_empty(),
            Descriptor::Limit(limit) => *limit != usize::MAX,
        }
    }

    /// The limit of a `LimitDescriptor`.
    pub(crate) fn as_limit(&self) -> Option<usize> {
        match self {
            Descriptor::Limit(limit) => Some(*limit),
            _ => None,
        }
    }

    /// `is_ascending(0)` of a sort: the direction of its first column.
    fn first_direction(&self) -> Option<bool> {
        match self {
            Descriptor::Sort { ascending, .. } => ascending.first().copied(),
            _ => None,
        }
    }

    /// `need_indexpair()`: whether this works on index pairs, and not on keys.
    pub(crate) fn needs_index_pairs(&self) -> bool {
        !matches!(self, Descriptor::Limit(_))
    }

    /// `get_description(table)`
    fn description(&self, table: &Table, out: &mut Vec<u8>) {
        match self {
            Descriptor::Sort { columns, ascending } => {
                out.extend_from_slice(b"SORT(");
                describe_columns(columns, table, Some(ascending), out);
            }
            Descriptor::Distinct { columns } => {
                out.extend_from_slice(b"DISTINCT(");
                describe_columns(columns, table, None, out);
            }
            Descriptor::Limit(limit) => {
                out.extend_from_slice(b"LIMIT(");
                out.extend_from_slice(limit.to_string().as_bytes());
                out.push(b')');
            }
        }
    }

    /// `collect_dependencies(table, keys)`: the tables that the links of the columns go to.
    fn collect_dependencies(&self, table: &Table, keys: &mut Vec<u32>) {
        let (Descriptor::Sort { columns, .. } | Descriptor::Distinct { columns }) = self else { return };
        for path in columns {
            let Some((_, links)) = path.split_last() else { continue };
            let mut current: &Table = table;
            for column in links {
                let target = column.target_table(current);
                // SAFETY: a ref to a table of the group, which keeps the memory of its accessors.
                if !unsafe { crate::table_ref::const_table_ref_bool(&target) } {
                    return;
                }
                // SAFETY: the ref is valid, as checked above.
                let target = unsafe { Table::from_ptr(target.table) };
                keys.push(target.key());
                current = target;
            }
        }
    }

    /// `sorter(table, pairs)`
    fn sorter<'a>(&'a self, table: &'a Table, pairs: &[IndexPair]) -> Sorter<'a> {
        match self {
            Descriptor::Sort { columns, ascending } => Sorter::new(columns, ascending, table, pairs), // Throws
            Descriptor::Distinct { columns } => Sorter::new(columns, &vec![true; columns.len()], table, pairs), // Throws
            Descriptor::Limit(_) => Sorter::empty(),
        }
    }

    /// `execute(pairs, sorter, next)` of a sort or a distinct.
    fn execute_on_pairs(&self, pairs: &mut IndexPairs, sorter: &Sorter, next: Option<&Descriptor>) {
        match self {
            Descriptor::Sort { .. } => sort_pairs(pairs, sorter, next), // Throws
            Descriptor::Distinct { .. } => distinct_pairs(pairs, sorter, next), // Throws
            Descriptor::Limit(_) => {}
        }
    }

    /// `execute(table, keys, next)` of a limit: only the first keys stay.
    fn execute_on_keys(&self, keys: &VecCell<i64>) {
        if let Descriptor::Limit(limit) = *self {
            if keys.len() > limit {
                keys.resize(limit, NULL_KEY);
            }
        }
    }
}

// --- Sorter -----------------------------------------------------------------------------------

/// `BaseDescriptor::IndexPair`: the key of an object, its index in the view, and the value of the
/// first column to sort by.
#[derive(Clone, Copy)]
pub(crate) struct IndexPair {
    pub(crate) key: i64,
    index_in_view: usize,
    cached_value: Mixed,
}

impl IndexPair {
    pub(crate) fn new(key: i64, index_in_view: usize) -> Self {
        IndexPair { key, index_in_view, cached_value: Mixed::NULL }
    }
}

/// `BaseDescriptor::IndexPairs`
#[derive(Default)]
pub(crate) struct IndexPairs {
    pub(crate) pairs: Vec<IndexPair>,
    /// `m_removed_by_limit`
    removed_by_limit: usize,
}

/// `Sorter::SortColumn`
struct SortColumn<'a> {
    /// The key at the end of the links for each index in the view, if the column is behind links.
    translated_keys: Vec<i64>,
    table: &'a Table,
    column: &'a ColumnKey,
    ascending: bool,
}

/// `BaseDescriptor::Sorter`: the order of index pairs by the columns of a descriptor.
pub(crate) struct Sorter<'a> {
    columns: Vec<SortColumn<'a>>,
    /// The values of the objects of each column after the first, by the low byte of their key.
    cache: Vec<RefCell<Vec<(i64, Mixed)>>>,
}

fn invalid_sort(message: &[u8]) -> ! {
    throw(Class::InvalidArgument, InvalidSortDescriptor, message)
}

impl<'a> Sorter<'a> {
    fn empty() -> Self {
        Sorter { columns: Vec::new(), cache: Vec::new() }
    }

    /// `Sorter(columns, ascending, table, pairs)`
    fn new(column_lists: &'a [ColumnPath], ascending: &[bool], root: &'a Table, pairs: &[IndexPair]) -> Self {
        assert!(!column_lists.is_empty() && column_lists.len() == ascending.len());
        let translated_size = pairs.iter().map(|pair| pair.index_in_view).max().map_or(0, |max| max + 1);
        let mut columns = Vec::with_capacity(column_lists.len());
        for (path, &ascending) in column_lists.iter().zip(ascending) {
            let Some(last) = path.last() else { invalid_sort(b"Missing property") };
            if last.is_collection() {
                invalid_sort(b"Cannot sort on a collection property");
            }
            if path.len() == 1 {
                columns.push(SortColumn { translated_keys: Vec::new(), table: root, column: last, ascending });
                continue;
            }
            let mut tables = vec![root];
            for column in &path[..path.len() - 1] {
                let table = *tables.last().unwrap();
                if !table.has_column(column.col) {
                    invalid_sort(b"Invalid property");
                }
                if !(col_type(column.col) == COL_TYPE_LINK && !has_attr(column.col, ATTR_LIST)) {
                    invalid_sort(b"All but last property must be a link");
                }
                let target = crate::table::columns::get_link_target(table, column.col);
                // SAFETY: as `unchecked_ptr()` in C++: the target table of a link column is alive.
                tables.push(unsafe { Table::from_ptr(target.table) });
            }
            let mut translated_keys = vec![NULL_KEY; translated_size];
            for pair in pairs {
                let mut key = pair.key;
                for (column, table) in path[..path.len() - 1].iter().zip(&tables) {
                    let obj = table.clusters.get(key); // Throws
                    key = column.link_target(&obj); // Throws
                    if key == NULL_KEY || is_unresolved(key) {
                        key = NULL_KEY;
                        break;
                    }
                }
                translated_keys[pair.index_in_view] = key;
            }
            columns.push(SortColumn { translated_keys, table: tables[tables.len() - 1], column: last, ascending });
        }
        let cache = (1..column_lists.len()).map(|_| RefCell::new(Vec::new())).collect();
        Sorter { columns, cache }
    }

    /// `has_links()`
    fn has_links(&self) -> bool {
        self.columns.iter().any(|column| !column.translated_keys.is_empty())
    }

    /// `any_is_null(pair)`: whether a link on the way to a column is null.
    fn any_is_null(&self, pair: &IndexPair) -> bool {
        self.columns
            .iter()
            .any(|column| !column.translated_keys.is_empty() && column.translated_keys[pair.index_in_view] == NULL_KEY)
    }

    /// The value of column `t` (not the first) of the object `key`, through the cache.
    fn cached_value(&self, t: usize, key: i64) -> Mixed {
        let mut cache = self.cache[t - 1].borrow_mut();
        if cache.is_empty() {
            cache.resize(256, (NULL_KEY, Mixed::NULL));
        }
        let slot = &mut cache[(key & 0xff) as usize];
        if slot.0 != key {
            let column = &self.columns[t];
            let obj = column.table.clusters.get(key); // Throws
            *slot = (key, column.column.value(&obj)); // Throws
        }
        slot.1
    }

    /// `operator()(i, j, total_ordering)`: whether `i` goes before `j`.
    fn less(&self, i: &IndexPair, j: &IndexPair, total_ordering: bool) -> bool {
        for (t, column) in self.columns.iter().enumerate() {
            let (mut key_i, mut key_j) = (i.key, j.key);
            if !column.translated_keys.is_empty() {
                key_i = column.translated_keys[i.index_in_view];
                key_j = column.translated_keys[j.index_in_view];
                let (null_i, null_j) = (key_i == NULL_KEY, key_j == NULL_KEY);
                if null_i && null_j {
                    continue;
                }
                if null_i || null_j {
                    // Null links go to the end if ascending, else to the beginning.
                    return column.ascending != null_i;
                }
            }
            let c = if t == 0 {
                // SAFETY: the values are of objects of the view, whose strings are readable.
                unsafe { crate::mixed::compare(&i.cached_value, &j.cached_value) }
            } else {
                let value_i = self.cached_value(t, key_i); // Throws
                let value_j = self.cached_value(t, key_j); // Throws
                // SAFETY: as above.
                unsafe { crate::mixed::compare(&value_i, &value_j) }
            };
            if c != 0 {
                return if column.ascending { c < 0 } else { c > 0 };
            }
        }
        total_ordering && i.index_in_view < j.index_in_view
    }

    /// `cache_first_column(pairs)`: the values of the first column go into the pairs.
    fn cache_first_column(&self, pairs: &mut [IndexPair]) {
        let Some(column) = self.columns.first() else { return };
        for pair in pairs {
            let mut key = pair.key;
            if !column.translated_keys.is_empty() {
                key = column.translated_keys[pair.index_in_view];
                if key == NULL_KEY {
                    pair.cached_value = Mixed::NULL;
                    continue;
                }
            }
            let obj = column.table.clusters.get(key); // Throws
            pair.cached_value = column.column.value(&obj); // Throws
        }
    }
}

/// `DistinctDescriptor::execute(pairs, sorter, next)`
fn distinct_pairs(v: &mut IndexPairs, sorter: &Sorter, next: Option<&Descriptor>) {
    // The pairs with a null link on the way to a column go.
    if sorter.has_links() {
        v.pairs.retain(|pair| !sorter.any_is_null(pair));
    }
    crate::std_sort::sort(&mut v.pairs, |a, b| sorter.less(a, b, true)); // Throws
    // std::unique with "not less than", which is "equal" once sorted: the first of each run stays.
    v.pairs.dedup_by(|b, a| !sorter.less(a, b, false)); // Throws
    if !next.is_some_and(|next| next.kind() == DESCRIPTOR_TYPE_SORT) {
        // The order before: that of the view, or of the sort before.
        crate::std_sort::sort(&mut v.pairs, |a, b| a.index_in_view < b.index_in_view);
    }
}

/// `SortDescriptor::execute(pairs, sorter, next)`
fn sort_pairs(v: &mut IndexPairs, sorter: &Sorter, next: Option<&Descriptor>) {
    let limit = next.and_then(Descriptor::as_limit).unwrap_or(usize::MAX);
    // If the limit is below a sixteenth of the size, an insertion into a smaller vector is quicker.
    if limit < v.pairs.len() >> 4 {
        let mut buffer: Vec<IndexPair> = Vec::with_capacity(limit + 1);
        for &pair in &v.pairs {
            // std::lower_bound
            let at = buffer.partition_point(|element| sorter.less(element, &pair, true)); // Throws
            buffer.insert(at, pair);
            if buffer.len() > limit {
                buffer.pop();
            }
        }
        v.removed_by_limit += v.pairs.len() - limit;
        v.pairs.truncate(limit);
        v.pairs.copy_from_slice(&buffer);
    } else {
        crate::std_sort::sort(&mut v.pairs, |a, b| sorter.less(a, b, true)); // Throws
    }
    // A distinct after this must keep the first of the sorted order, which has the lowest index.
    if next.is_some() {
        for (ndx, pair) in v.pairs.iter_mut().enumerate() {
            pair.index_in_view = ndx;
        }
    }
}

/// `sorter(table, pairs)`, `cache_first_column(pairs)`, then `execute(pairs, sorter, next)`.
pub(crate) fn execute_on_pairs(descriptor: &Descriptor, table: &Table, pairs: &mut IndexPairs, next: Option<&Descriptor>) {
    let sorter = descriptor.sorter(table, &pairs.pairs); // Throws
    sorter.cache_first_column(&mut pairs.pairs); // Throws
    descriptor.execute_on_pairs(pairs, &sorter, next); // Throws
}

/// `execute(table, keys, next)` of a descriptor that works on keys.
pub(crate) fn execute_on_keys(descriptor: &Descriptor, keys: &VecCell<i64>) {
    descriptor.execute_on_keys(keys);
}

// --- DescriptorOrdering -----------------------------------------------------------------------

/// A vector of an ordering. Reads of a frozen `Results` and of copied query handles can run on several
/// threads at once, as reads of a `std::vector` can in C++, so the vector is behind a lock and not a
/// `RefCell`, whose borrow count is not atomic. Nothing calls back into the same ordering while it holds
/// the lock.
struct Locked<T>(Mutex<Vec<T>>);

impl<T> Locked<T> {
    const fn new() -> Self {
        Locked(Mutex::new(Vec::new()))
    }

    fn borrow(&self) -> MutexGuard<'_, Vec<T>> {
        // A panic while the lock was held left the vector whole: each change is one call on it.
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn borrow_mut(&self) -> MutexGuard<'_, Vec<T>> {
        self.borrow()
    }

    fn take(&self) -> Vec<T> {
        core::mem::take(&mut *self.borrow())
    }

    fn replace(&self, value: Vec<T>) -> Vec<T> {
        core::mem::replace(&mut *self.borrow(), value)
    }
}

/// `DescriptorOrdering`: the descriptors that a view is sorted, made distinct and limited by.
pub struct DescriptorOrdering {
    /// `util::AtomicRefCountBase`: the owners of a shared ordering, less one.
    ref_count: AtomicUsize,
    descriptors: Locked<Descriptor>,
    /// The tables that the links of the columns go to, for the versions a view depends on.
    dependencies: Locked<u32>,
    /// Whether this is shared (on the heap, as a `bind_ptr`).
    shared: AtomicBool,
}

impl Default for DescriptorOrdering {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for DescriptorOrdering {
    /// `DescriptorOrdering(const DescriptorOrdering&)`: the descriptors, but not the dependencies.
    fn clone(&self) -> Self {
        let ordering = Self::new();
        let copy: Vec<Descriptor> = self.descriptors.borrow().clone(); // Throws
        ordering.descriptors.replace(copy);
        ordering
    }
}

impl DescriptorOrdering {
    pub(crate) const fn new() -> Self {
        DescriptorOrdering {
            ref_count: AtomicUsize::new(0),
            descriptors: Locked::new(),
            dependencies: Locked::new(),
            shared: AtomicBool::new(false),
        }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        (&raw const *self).cast_mut().cast()
    }

    /// The ordering at `p`.
    ///
    /// # Safety
    /// `p` must point to a live ordering.
    pub(crate) unsafe fn from_ptr<'a>(p: *const u8) -> &'a Self {
        // SAFETY: same contract.
        unsafe { &*p.cast() }
    }

    /// `DescriptorOrdering(DescriptorOrdering&&)`: a new ordering with the descriptors and dependencies
    /// of this, which is left with none.
    pub(crate) fn take(&self) -> Self {
        let ordering = Self::new();
        ordering.descriptors.replace(self.descriptors.take());
        ordering.dependencies.replace(self.dependencies.take());
        ordering
    }

    /// `operator=(const DescriptorOrdering&)`: the descriptors of `other`; the dependencies stay.
    pub(crate) fn assign(&self, other: &DescriptorOrdering) {
        if core::ptr::eq(self, other) {
            return;
        }
        let copy: Vec<Descriptor> = other.descriptors.borrow().clone(); // Throws
        *self.descriptors.borrow_mut() = copy;
    }

    /// `operator=(DescriptorOrdering&&)`
    pub(crate) fn move_assign(&self, other: &DescriptorOrdering) {
        if core::ptr::eq(self, other) {
            return;
        }
        self.descriptors.replace(other.descriptors.take());
        self.dependencies.replace(other.dependencies.take());
    }

    pub(crate) fn len(&self) -> usize {
        self.descriptors.borrow().len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The descriptor at `ndx`, if there is one.
    pub(crate) fn get(&self, ndx: usize) -> Option<Descriptor> {
        self.descriptors.borrow().get(ndx).cloned()
    }

    /// Calls `f` with the descriptors.
    pub(crate) fn with_descriptors<R>(&self, f: impl FnOnce(&[Descriptor]) -> R) -> R {
        f(&self.descriptors.borrow())
    }

    /// `append_sort(sort, SortDescriptor::MergeMode::prepend)`, the only mode the port uses: a sort right
    /// after another goes before its columns.
    pub(crate) fn prepend_sort(&self, sort: Descriptor) {
        let Descriptor::Sort { columns, ascending } = sort else { return };
        if columns.is_empty() {
            return;
        }
        let mut descriptors = self.descriptors.borrow_mut();
        if let Some(Descriptor::Sort { columns: previous, ascending: previous_ascending }) = descriptors.last_mut() {
            previous.splice(0..0, columns);
            previous_ascending.splice(0..0, ascending);
            return;
        }
        descriptors.push(Descriptor::Sort { columns, ascending });
    }

    /// `append_distinct(distinct)`
    pub(crate) fn append_distinct(&self, columns: Vec<ColumnPath>) {
        if !columns.is_empty() {
            self.descriptors.borrow_mut().push(Descriptor::Distinct { columns });
        }
    }

    /// `append_limit(limit)`
    pub(crate) fn append_limit(&self, limit: usize) {
        if limit != usize::MAX {
            self.descriptors.borrow_mut().push(Descriptor::Limit(limit));
        }
    }

    /// `append(const DescriptorOrdering&)`
    pub(crate) fn append_copy(&self, other: &DescriptorOrdering) {
        let copy: Vec<Descriptor> = other.descriptors.borrow().clone(); // Throws
        self.descriptors.borrow_mut().extend(copy);
    }

    /// `append(DescriptorOrdering&&)`
    pub(crate) fn append_move(&self, other: &DescriptorOrdering) {
        let moved = other.descriptors.take();
        self.descriptors.borrow_mut().extend(moved);
    }

    fn any_of_kind(&self, kind: i32) -> bool {
        self.descriptors.borrow().iter().any(|descriptor| {
            assert!(descriptor.is_valid());
            descriptor.kind() == kind
        })
    }

    /// `will_apply_sort()`
    pub(crate) fn will_apply_sort(&self) -> bool {
        self.any_of_kind(DESCRIPTOR_TYPE_SORT)
    }

    /// `will_apply_distinct()`
    pub(crate) fn will_apply_distinct(&self) -> bool {
        self.any_of_kind(DESCRIPTOR_TYPE_DISTINCT)
    }

    /// `will_apply_limit()`
    pub(crate) fn will_apply_limit(&self) -> bool {
        self.any_of_kind(DESCRIPTOR_TYPE_LIMIT)
    }

    /// `get_min_limit()`
    pub(crate) fn min_limit(&self) -> Option<usize> {
        self.descriptors.borrow().iter().filter_map(Descriptor::as_limit).min()
    }

    /// The direction of the last sort, true for ascending, and whether there is a distinct. This is
    /// all that matters for a collection of plain values.
    pub(crate) fn sort_and_distinct(&self) -> (Option<bool>, bool) {
        let (mut sort_order, mut distinct) = (None, false);
        for descriptor in self.descriptors.borrow().iter() {
            match descriptor {
                Descriptor::Sort { .. } => sort_order = descriptor.first_direction(),
                Descriptor::Distinct { .. } => distinct = true,
                Descriptor::Limit(_) => {}
            }
        }
        (sort_order, distinct)
    }

    /// `get_description(table)`: the descriptions, separated by spaces.
    pub(crate) fn description(&self, table: &Table) -> Vec<u8> {
        let mut out = Vec::new();
        for (ndx, descriptor) in self.descriptors.borrow().iter().enumerate() {
            if ndx > 0 {
                out.push(b' ');
            }
            descriptor.description(table, &mut out); // Throws
        }
        out
    }

    /// `collect_dependencies(table)`
    pub(crate) fn collect_dependencies(&self, table: &Table) {
        let mut keys = Vec::new();
        for descriptor in self.descriptors.borrow().iter() {
            descriptor.collect_dependencies(table, &mut keys); // Throws
        }
        *self.dependencies.borrow_mut() = keys;
    }

    /// `get_versions(group, versions)`: adds the versions of the tables that the descriptors use.
    pub(crate) fn add_versions(&self, group: Option<&Group>, versions: &mut TableVersions) {
        for &key in self.dependencies.borrow().iter() {
            let group = group.expect("an ordering with dependencies has a group");
            let content_version = group.attached_table(key).content_version(); // Throws
            versions.push(TableVersion { table: key, content_version }); // Throws
        }
    }

    // --- util::bind_ptr<DescriptorOrdering> ---

    /// `new DescriptorOrdering(...)` for a `bind_ptr`, with no owner yet.
    pub(crate) fn into_shared(self) -> *mut u8 {
        self.shared.store(true, Ordering::Relaxed);
        Box::into_raw(Box::new(self)).cast()
    }

    /// `bind_ptr` copy: one more owner.
    ///
    /// # Safety
    /// `p` must be null or a shared ordering.
    pub(crate) unsafe fn bind(p: *mut u8) {
        if !p.is_null() {
            // SAFETY: same contract.
            unsafe { Self::from_ptr(p) }.ref_count.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// `bind_ptr` release: the last owner deletes the ordering.
    ///
    /// # Safety
    /// `p` must be null or a shared ordering, whose reference the caller gives up.
    pub(crate) unsafe fn unbind(p: *mut u8) {
        if p.is_null() {
            return;
        }
        // SAFETY: same contract.
        let ordering = unsafe { Self::from_ptr(p) };
        assert!(ordering.shared.load(Ordering::Relaxed));
        if ordering.ref_count.fetch_sub(1, Ordering::SeqCst) == 1 {
            // SAFETY: the last owner had the box that `into_shared` made.
            drop(unsafe { Box::from_raw(p.cast::<DescriptorOrdering>()) });
        }
    }
}
