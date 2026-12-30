//! Port of `object-store/impl/deep_change_checker.cpp`: whether an object, or one to which it has links, was
//! changed.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};

use super::change_info::TransactionChangeInfo;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::set_t::Set;
use crate::dictionary::Dictionary;
use crate::group::Group;
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::obj::{
    col_has, col_type, Obj, ATTR_DICTIONARY, ATTR_LIST, ATTR_SET, COL_NULL, CT_BACKLINK, CT_LINK,
    CT_MIXED, NULL_KEY,
};
use crate::set::lnk_set::LnkSet;
use crate::table::columns::{get_opposite_column, get_opposite_table_key};
use crate::table::Table;
use crate::types::{data_type, ObjLink};

/// The columns that lead from an object to a value, each with its table.
pub(crate) type KeyPath = Vec<(u32, i64)>;
/// `KeyPathArray`
pub(crate) type KeyPathArray = Vec<KeyPath>;

/// `DeepChangeChecker::RelatedTable`: a table that can be reached by links, and its columns with links.
pub(crate) struct RelatedTable {
    pub(crate) table: u32,
    links: Vec<i64>,
}

/// The table that the links of a column are to.
fn target_table(table: &Table, col: i64) -> &Table {
    table.group().table(get_opposite_table_key(table, col)) // Throws
}

/// What the checkers read.
#[derive(Clone, Copy)]
pub(crate) struct Changes<'a> {
    pub(crate) info: &'a TransactionChangeInfo,
    pub(crate) root_table: &'a Table,
    pub(crate) related_tables: &'a [RelatedTable],
    pub(crate) key_paths: &'a [KeyPath],
}

// ---------------------------------------------------------------------------
// DeepChangeChecker
// ---------------------------------------------------------------------------

/// How many links are followed.
const MAX_DEPTH: usize = 4;

#[derive(Clone, Copy)]
struct Step {
    obj: i64,
    col: i64,
    /// Whether an object behind this link was not checked, because it is too deep or was on the path already.
    depth_exceeded: bool,
}

/// `DeepChangeChecker`: whether an object, or one up to [`MAX_DEPTH`] links away, was changed.
pub(crate) struct DeepChangeChecker<'a> {
    changes: Changes<'a>,
    /// If a change counts only in some columns, those of the root table and of all tables. Otherwise these are empty.
    columns_in_root_table: Vec<i64>,
    columns: Vec<i64>,
    /// For each table, the objects that have no changes in or behind them.
    not_modified: HashMap<u32, HashSet<i64>>,
    path: [Step; MAX_DEPTH],
}

impl<'a> DeepChangeChecker<'a> {
    pub(crate) fn new(changes: Changes<'a>, all_callbacks_filtered: bool) -> Self {
        let filters = if all_callbacks_filtered { changes.key_paths } else { &[] };
        DeepChangeChecker {
            changes,
            columns_in_root_table: filters.iter().filter_map(|path| path.first()).map(|(_, col)| *col).collect(),
            columns: filters.iter().flatten().map(|(_, col)| *col).collect(),
            not_modified: HashMap::new(),
            path: [Step { obj: NULL_KEY, col: COL_NULL, depth_exceeded: false }; MAX_DEPTH],
        }
    }

    /// `operator()(obj)`
    pub(crate) fn is_changed(&mut self, obj: i64) -> bool {
        let Changes { info, root_table, .. } = self.changes;
        // First check if the object was modified directly. Skip this if we're looking for modifications of objects in
        // different tables only.
        if info.table(root_table.key()).is_some_and(|changes| changes.is_modified(obj, &self.columns_in_root_table)) {
            return true;
        }
        // The key of a removed object has no links.
        obj >= NULL_KEY && self.check_object(root_table, obj, 0)
    }

    /// `check_row(...)`
    fn check_object(&mut self, table: &Table, obj: i64, depth: usize) -> bool {
        // The root object was checked already.
        if depth > 0
            && self.changes.info.table(table.key()).is_some_and(|changes| changes.is_modified(obj, &self.columns))
        {
            return true;
        }
        // The object wasn't modified, so we move further down the object graph, except when it is too deep already.
        if depth + 1 == MAX_DEPTH {
            self.path.iter_mut().for_each(|step| step.depth_exceeded = true);
            return false;
        }
        if self.not_modified.get(&table.key()).is_some_and(|objects| objects.contains(&obj)) {
            return false;
        }
        let is_changed = self.check_links(table, obj, depth);
        if !is_changed && (depth == 0 || !self.path[depth - 1].depth_exceeded) {
            self.not_modified.entry(table.key()).or_default().insert(obj);
        }
        is_changed
    }

    /// `check_outgoing_links(...)`
    fn check_links(&mut self, table: &Table, key: i64, depth: usize) -> bool {
        let related: &'a [RelatedTable] = self.changes.related_tables;
        let Some(links) = related.iter().find(|related| related.table == table.key()).map(|related| &related.links)
        else {
            return false;
        };
        if links.is_empty() {
            return false;
        }
        let obj = table.clusters.get(key); // Throws
        links.iter().any(|&col| {
            // Check if we're already checking if the destination of the link is modified, and if not add it to the path
            if let Some(first) = self.path[..depth].iter().position(|step| step.obj == key && step.col == col) {
                // Mark all of those between them as depth exceeded, as they are not fully checked.
                self.path[first..depth].iter_mut().for_each(|step| step.depth_exceeded = true);
                return false;
            }
            self.path[depth] = Step { obj: key, col, depth_exceeded: false };

            // A link that is null, or to a removed object, has nothing behind it.
            let mut is_changed = |link: ObjLink, target: Option<&Table>| {
                let target = target.unwrap_or_else(|| table.group().table(link.table)); // Throws
                self.check_object(target, link.key, depth + 1)
            };
            any_link(table, &obj, col, &mut is_changed) // Throws
        })
    }
}

/// Whether `f` is true for one of the links in this column. It gets the table with them, if all are to the same one.
fn any_link(table: &Table, obj: &Obj, col: i64, f: &mut dyn FnMut(ObjLink, Option<&Table>) -> bool) -> bool {
    // Throws
    if col_type(col) == CT_LINK && !col_has(col, ATTR_DICTIONARY) {
        let target = target_table(table, col);
        let mut check = |key: i64| key > NULL_KEY && f(ObjLink::new(key, target.key()), Some(target));
        return if col_has(col, ATTR_LIST) {
            LnkLst::with_owner(obj, col, |list| (0..list.len()).any(|i| check(list.get(i))))
        } else if col_has(col, ATTR_SET) {
            LnkSet::with_owner(obj, col, |set| (0..set.len()).any(|i| check(set.get(i))))
        } else {
            check(obj.link_key(col))
        };
    }
    let mut check = |link: Option<ObjLink>| link.is_some_and(|link| link.key >= NULL_KEY && f(link, None));
    if col_has(col, ATTR_DICTIONARY) {
        Dictionary::with_owner(obj, col, |dictionary| {
            (0..dictionary.len()).any(|i| {
                let value = dictionary.value(i);
                check(value.is_type(data_type::TYPED_LINK).then(|| value.link()))
            })
        })
    } else if col_type(col) != CT_MIXED {
        false
    } else if col_has(col, ATTR_LIST) {
        LstMixed::with_owner(obj, col, |list| {
            (0..list.len()).any(|i| {
                let value = list.get(i);
                check(value.is_type(data_type::TYPED_LINK).then(|| value.link()))
            })
        })
    } else if col_has(col, ATTR_SET) {
        Set::<MixE>::with_owner(obj, col, |set| {
            (0..set.len()).any(|i| {
                let value = set.get(i);
                check(value.is_type(data_type::TYPED_LINK).then(|| value.link()))
            })
        })
    } else {
        let value = obj.value(col);
        check(value.is_type(data_type::TYPED_LINK).then(|| value.link()))
    }
}

// ---------------------------------------------------------------------------
// CollectionKeyPathChangeChecker, ObjectKeyPathChangeChecker
// ---------------------------------------------------------------------------

impl Changes<'_> {
    /// `ObjectKeyPathChangeChecker::operator()(obj)`: the columns of the object through which a key path leads to a
    /// change. A column can be in the result more than once.
    pub(crate) fn changed_columns(&self, obj: i64) -> Vec<i64> {
        let mut changed = Vec::new();
        for path in self.key_paths {
            if let Some((_, first)) = path.first() {
                self.find_changes(path, self.root_table, obj, &mut || changed.push(*first)); // Throws
            }
        }
        changed
    }

    /// `CollectionKeyPathChangeChecker::operator()(obj)`
    pub(crate) fn has_changed_columns(&self, obj: i64) -> bool {
        // If the object is deleted then we don't need to check for changes
        obj >= NULL_KEY && !self.changed_columns(obj).is_empty()
    }

    fn is_changed(&self, table: u32, obj: i64, col: i64) -> bool {
        // An object that was inserted counts too, because a link that leads to it can be new.
        self.info.table(table).is_some_and(|changes| changes.is_modified(obj, &[col]) || changes.is_inserted(obj))
    }

    /// `find_changed_columns(...)`: calls `found` for each change of a value at the end of the path from this object,
    /// or of a link on the way.
    fn find_changes(&self, path: &[(u32, i64)], table: &Table, key: i64, found: &mut dyn FnMut()) {
        let Some((&(path_table, col), rest)) = path.split_first() else { return };
        if self.is_changed(path_table, key, col) {
            // If an object along the path was changed, the rest of it does not need to be checked.
            found();
            return;
        }
        match col_type(col) {
            CT_LINK | CT_MIXED => {}
            CT_BACKLINK => {
                let obj = table.clusters.get(key); // Throws
                let origin = target_table(table, col); // Throws
                let origin_col = get_opposite_column(table, col);
                for i in 0..obj.backlink_count_in(col) {
                    let key = obj.backlink(col, i); // Throws
                    if !rest.is_empty() {
                        self.find_changes(rest, origin, key, found); // Throws
                    } else if self.is_changed(origin.key(), key, origin_col) {
                        found();
                    }
                }
                return;
            }
            // Only a column with links has more behind it.
            _ => return,
        }
        let obj = table.clusters.get(key); // Throws
        any_link(table, &obj, col, &mut |link, target| {
            let target = target.unwrap_or_else(|| table.group().table(link.table)); // Throws
            self.find_changes(rest, target, link.key, found); // Throws
            false
        }); // Throws
    }
}

// ---------------------------------------------------------------------------
// find_related_tables
// ---------------------------------------------------------------------------

/// The tables and columns with links from and to a table.
#[derive(Default)]
struct LinkInfo {
    forward_links: Vec<i64>,
    forward_tables: Vec<u32>,
    backlink_tables: Vec<u32>,
    is_processed: bool,
}

/// `DeepChangeChecker::find_related_tables(out, table, key_paths)`: the table, and all that can be reached from it by
/// links. Backlinks count only if a key path has them.
pub(crate) fn find_related_tables(root: &Table, key_paths: &[KeyPath]) -> Vec<RelatedTable> {
    let group: &Group = root.group();
    // Build up the complete forward mapping from the back links.
    // Following forward link columns does not account for TypedLink values as part of Dictionary<String, Mixed>,
    // which do not have a fixed table.
    let mut mapping = BTreeMap::<u32, LinkInfo>::new();
    group.for_each_table_key(|key| {
        let table = group.table(key); // Throws
        for col in table.backlink_columns_by_leaf() {
            let origin = get_opposite_table_key(table, col);
            let links = mapping.entry(origin).or_default();
            links.forward_links.push(get_opposite_column(table, col));
            links.forward_tables.push(key);
            // Backlinks can be used in a key path array, and then lead to other tables.
            if key_paths.iter().flatten().any(|step| *step == (key, col)) {
                mapping.entry(key).or_default().backlink_tables.push(origin);
            }
        }
    }); // Throws

    // Remove duplicates: more than one column can have links to the same table, and a column of `Mixed` has them to
    // more than one.
    for info in mapping.values_mut() {
        info.forward_links.sort_unstable();
        info.forward_links.dedup();
        info.forward_tables.sort_unstable();
        info.forward_tables.dedup();
    }

    let mut related = Vec::new();
    let mut to_check = vec![root.key()];
    while let Some(table) = to_check.pop() {
        let info = mapping.entry(table).or_default();
        if core::mem::replace(&mut info.is_processed, true) {
            continue;
        }
        related.push(RelatedTable { table, links: core::mem::take(&mut info.forward_links) });
        to_check.append(&mut info.forward_tables);
        to_check.append(&mut info.backlink_tables);
    }
    related
}
