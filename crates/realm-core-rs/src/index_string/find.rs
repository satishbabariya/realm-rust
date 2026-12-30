//! Searches: for a value, for a string in any case, for the start of a string, and for duplicates.

use std::collections::BTreeSet;

use super::{create_key, matched_part, ClusterColumn, KeyList, List, StringIndex, Value, KEY_LENGTH};
use crate::abi::array::NodeView;
use crate::format::Elements;
use crate::types::Mixed;
use crate::unicode::case_map;

/// The objects that have a value.
pub(crate) enum Matches {
    None,
    One(i64),
    /// Elements `start..end` of the integer tree at `ref`.
    Column { r#ref: usize, start: usize, end: usize },
}

// ---------------------------------------------------------------------------
// Lists of object keys (`SortedListComparator`)
// ---------------------------------------------------------------------------

/// `find_start_of_unsorted`: the first key in the list whose object has `value`, or else the first one with a greater value.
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

fn has_duplicates_in_list(list: &KeyList, column: &ClusterColumn) -> bool {
    let len = list.len();
    if len <= 1 {
        return false;
    }
    // Since the list is kept in sorted order, the first and last values will be the same only if the whole list is storing
    // duplicate values.
    if column.value(list.get(0)) == column.value(list.get(len - 1)) {
        return true;
    }
    // There may also be several short lists combined, so we need to check each of these individually for duplicates.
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
// Nodes
// ---------------------------------------------------------------------------

/// What the index has for a key.
enum Entry<'a> {
    /// The key of the one object.
    Object(i64),
    List(List<'a>),
    /// An index for the next bytes of the values.
    Index(NodeView<'a>),
}

impl<'a> Entry<'a> {
    /// Element `ndx` of a leaf.
    fn of(leaf: NodeView<'a>, ndx: usize) -> Self {
        match leaf.child(ndx) {
            // It is a tagged integer.
            None => Entry::Object((leaf.elements().get(ndx) as u64 >> 1) as i64),
            Some(node) if node.header.context_flag() => Entry::Index(node),
            Some(_) => Entry::List(List::of_view(leaf, ndx)),
        }
    }
}

fn keys_of(node: NodeView<'_>) -> Elements<'_> {
    child(node, 0).elements()
}

fn child(node: NodeView<'_>, ndx: usize) -> NodeView<'_> {
    node.child(ndx).expect("the element is the ref of a node")
}

/// Looks up a key in `node` and its children. Returns the entry in the leaf.
fn find_in_level(mut node: NodeView<'_>, key: i32) -> Option<Entry<'_>> {
    let key = i64::from(key);
    loop {
        let keys = keys_of(node);
        let pos = keys.partition_point(|other| other < key);
        // If key is outside range, we know there can be no match
        if pos == keys.len() {
            return None;
        }
        if !node.header.is_inner_bptree_node() {
            return (keys.get(pos) == key).then(|| Entry::of(node, pos + 1));
        }
        node = child(node, pos + 1);
    }
}

/// The entry for a value.
enum Found<'a> {
    /// The key of an object, and what its value has in common with the one that was looked for.
    Object(i64, Option<&'a [u8]>),
    List(List<'a>),
}

/// Looks up the parts of a value, from one index to the next.
fn find_entry<'a>(mut node: NodeView<'a>, index_data: Option<&'a [u8]>) -> Option<Found<'a>> {
    let mut offset = 0;
    loop {
        // If the offset exceeds the string length, the key will be 0
        let key = create_key(index_data, offset);
        match find_in_level(node, key)? {
            Entry::Index(index) => node = index,
            Entry::Object(object) => return Some(Found::Object(object, matched_part(offset, key, index_data))),
            Entry::List(list) => return Some(Found::List(list)),
        }
        offset += KEY_LENGTH;
    }
}

/// Adds all the keys under an entry (`get_all_keys_below`).
fn add_all_below(keys: &mut BTreeSet<i64>, entry: Entry) {
    match entry {
        Entry::Object(key) => {
            keys.insert(key);
        }
        Entry::Index(index) => (1..index.header.size()).for_each(|ndx| add_all_below(keys, Entry::of(index, ndx))),
        Entry::List(list) => list.for_each(|key, _| {
            keys.insert(key);
        }),
    }
}

/// The lowest and the highest key for a string that has the part of `prefix` from `offset`. The bytes are signed.
fn prefix_range(prefix: &[u8], offset: usize) -> (i32, i32) {
    let part = &prefix[offset..prefix.len().min(offset + KEY_LENGTH)];
    let lower = part.iter().fold(0i32, |key, &c| (key << 8).wrapping_add(i32::from(c as i8)));
    // An empty part has a shift by 32, which does nothing.
    let shift = (KEY_LENGTH - part.len()) as u32 * 8;
    (lower.wrapping_shl(shift), lower.wrapping_add(1).wrapping_shl(shift).wrapping_sub(1))
}

/// Adds the keys for all strings that start with `prefix` (`_index_string_find_all_prefix`).
fn find_prefix(keys: &mut BTreeSet<i64>, prefix: &[u8], mut node: NodeView) {
    let mut offset = 0;
    loop {
        // Create 4 byte lower and upper key
        let (lower, upper) = prefix_range(prefix, offset);
        let (lower, upper) = (i64::from(lower), i64::from(upper));
        let node_keys = keys_of(node);
        let start = node_keys.partition_point(|key| key < lower);
        // If key is outside range, we know there can be no match
        if start == node_keys.len() {
            return;
        }

        if node.header.is_inner_bptree_node() {
            // Go on to the node that is past the end of the key range, or the last node
            for pos in start..node_keys.len() {
                find_prefix(keys, prefix, child(node, pos + 1));
                if node_keys.get(pos) > upper {
                    break;
                }
            }
            return;
        }

        let end = node_keys.partition_point(|key| key <= upper);
        if start == end {
            return;
        }
        if prefix.len() - offset <= KEY_LENGTH {
            (start..end).for_each(|pos| add_all_below(keys, Entry::of(node, pos + 1)));
            return;
        }
        // The strings are longer than this key, so there is one match at most, and it has an index for the rest. C++ takes what is
        // there for an index even if it is an object or a list: then the only string with this key ends with it.
        let Entry::Index(index) = Entry::of(node, start + 1) else { return };
        node = index;
        offset += KEY_LENGTH;
    }
}

fn has_duplicates(node: NodeView, column: &ClusterColumn) -> bool {
    (1..node.header.size()).any(|ndx| {
        if node.header.is_inner_bptree_node() {
            return has_duplicates(child(node, ndx), column);
        }
        match Entry::of(node, ndx) {
            Entry::Object(_) => false,
            Entry::Index(index) => has_duplicates(index, column),
            Entry::List(list) => has_duplicates_in_list(&list, column),
        }
    })
}

// ---------------------------------------------------------------------------
// Searches that ignore the case
// ---------------------------------------------------------------------------

/// `generate_key(upper, lower, permutation)`: the bytes of `lower` where the permutation has a bit, else those of `upper`. The
/// lowest bit is for the lowest byte.
fn generate_key(upper: i32, lower: i32, permutation: usize) -> i32 {
    let (upper, lower) = (upper.to_le_bytes(), lower.to_le_bytes());
    i32::from_le_bytes(core::array::from_fn(|i| if permutation >> i & 1 != 0 { lower[i] } else { upper[i] }))
}

/// A string in both cases, or `None` if it is not valid UTF-8. Null is the same as "".
struct AnyCase {
    upper: Option<Vec<u8>>,
    lower: Option<Vec<u8>>,
}

impl AnyCase {
    fn new(text: Option<&[u8]>) -> Self {
        let text = text.unwrap_or_default();
        AnyCase { upper: case_map(text, true), lower: case_map(text, false) }
    }

    /// The keys for all the ways to write the part from `offset`.
    fn keys(&self, offset: usize) -> Vec<i32> {
        let upper = create_key(self.upper.as_deref(), offset);
        let lower = create_key(self.lower.as_deref(), offset);
        let mut keys = Vec::with_capacity(1 << KEY_LENGTH);
        for permutation in 0..1 << KEY_LENGTH {
            let key = generate_key(upper, lower, permutation);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }

    fn is_equal_to(&self, text: Option<&[u8]>) -> bool {
        case_map(text.unwrap_or_default(), true) == self.upper
    }

    /// `from_list_all_ins`: adds the keys in `list` whose object has this string.
    fn find_in_list(&self, found: &mut Vec<i64>, list: &KeyList, column: &ClusterColumn) {
        let has_match = |value: Value| value.is_string() && self.upper.is_some() && self.is_equal_to(value.string());
        // optimization for the most common case, where all the strings under a given subindex are equal
        let first = column.value(list.get(0));
        if first == column.value(list.get(list.len() - 1)) {
            if has_match(first) {
                list.for_each(|key, _| found.push(key));
            }
            return;
        }
        // Very long strings can have a common prefix and end up in the same list, but still not be identical.
        found.extend(list.to_vec().into_iter().filter(|key| has_match(column.value(*key))));
    }
}

/// `index_string_all_ins`
fn find_any_case(root: NodeView, text: &AnyCase, column: &ClusterColumn) -> Vec<i64> {
    let mut found = Vec::new();
    // The nodes to look in, and for what.
    let mut items: Vec<_> = text.keys(0).into_iter().map(|key| (root, 0, key)).collect();
    while let Some((node, offset, key)) = items.pop() {
        match find_in_level(node, key) {
            Some(Entry::Object(object)) => {
                if text.is_equal_to(column.value(object).index_data(&mut [0; 16])) {
                    found.push(object);
                }
            }
            Some(Entry::List(list)) => text.find_in_list(&mut found, &list, column), // Throws
            Some(Entry::Index(index)) => {
                let offset = offset + KEY_LENGTH;
                items.extend(text.keys(offset).into_iter().map(|key| (index, offset, key)));
            }
            None => {}
        }
    }
    found.sort_unstable();
    found
}

// ---------------------------------------------------------------------------

impl StringIndex {
    /// The key of an object with the value, if the only one that can have it does.
    fn check(&self, object: i64, matched: Option<&[u8]>, value: &Value) -> Option<i64> {
        let column = self.column.get();
        let is_match = if column.full_word { Value::text(matched) == *value } else { column.value(object) == *value };
        is_match.then_some(object)
    }

    /// `find_first(value)`: the first object with this value. Text in the value must be readable.
    pub(crate) fn find_first(&self, value: &Mixed) -> Option<i64> {
        // SAFETY: the value is readable.
        let value = unsafe { Value::new(*value) };
        let column = self.column.get();
        let mut buffer = [0; 16];
        match find_entry(self.view(), value.index_data(&mut buffer))? {
            Found::Object(object, matched) => self.check(object, matched, &value),
            Found::List(list) if column.full_word => Some(list.get(0)),
            Found::List(list) => find_match(&column, &value, &list).map(|ndx| list.get(ndx)),
        }
    }

    /// `find_all_no_copy(value)`. Text in the value must be readable.
    pub(crate) fn matches(&self, value: &Mixed) -> Matches {
        // SAFETY: the value is readable.
        self.matches_of(&unsafe { Value::new(*value) })
    }

    /// `find_all_no_copy(value)` for a text.
    pub(super) fn matches_of_text(&self, text: &[u8]) -> Matches {
        self.matches_of(&Value::text(Some(text)))
    }

    fn matches_of(&self, value: &Value) -> Matches {
        let column = self.column.get();
        let mut buffer = [0; 16];
        let (list, start, end) = match find_entry(self.view(), value.index_data(&mut buffer)) {
            None => return Matches::None,
            Some(Found::Object(object, matched)) => {
                return self.check(object, matched, value).map_or(Matches::None, Matches::One);
            }
            Some(Found::List(list)) if column.full_word => {
                let len = list.len();
                (list, 0, len)
            }
            Some(Found::List(list)) => {
                let Some(start) = find_match(&column, value, &list) else { return Matches::None };
                if start == list.len() - 1 {
                    return Matches::One(list.get(start));
                }
                let end = find_end(&column, value, &list, start);
                (list, start, end)
            }
        };
        Matches::Column { r#ref: list.node_ref(), start, end }
    }

    /// The list of a [`Matches::Column`].
    pub(crate) fn key_list(&self, r#ref: usize) -> KeyList {
        // SAFETY: the ref is that of a list of this index.
        unsafe { KeyList::at(self.root.allocator(), r#ref) }
    }

    /// `find_all(value, case_insensitive)`. Text in the value must be readable.
    pub(crate) fn find_all(&self, value: &Mixed, ignore_case: bool) -> Vec<i64> {
        // SAFETY: the value is readable.
        let value = unsafe { Value::new(*value) };
        let column = self.column.get();
        if ignore_case && value.is_string() {
            return find_any_case(self.view(), &AnyCase::new(value.string()), &column); // Throws
        }
        let mut buffer = [0; 16];
        match find_entry(self.view(), value.index_data(&mut buffer)) {
            None => Vec::new(),
            Some(Found::Object(object, _)) if column.full_word => vec![object],
            Some(Found::Object(object, matched)) => self.check(object, matched, &value).into_iter().collect(),
            Some(Found::List(list)) if column.full_word => list.to_vec(),
            Some(Found::List(list)) => {
                let Some(start) = find_match(&column, &value, &list) else { return Vec::new() };
                (start..find_end(&column, &value, &list, start)).map(|ndx| list.get(ndx)).collect()
            }
        }
    }

    /// The objects with a string that starts with `prefix`.
    pub(super) fn find_prefix(&self, prefix: &[u8]) -> BTreeSet<i64> {
        let mut keys = BTreeSet::new();
        find_prefix(&mut keys, prefix, self.view());
        keys
    }

    /// `has_duplicate_values()`
    pub(crate) fn has_duplicate_values(&self) -> bool {
        has_duplicates(self.view(), &self.column.get())
    }
}
