//! The backlinks of an object: for each column with links to its table, the keys of the objects that
//! have such a link. And what changes the links to an object that goes away or gets another key.

use super::*;
use crate::cluster::leaf::Leaf;
use crate::collection_parent::elem::MixE;
use crate::collection_parent::set_t::{Set, SetElem};
use crate::dictionary::Dictionary;
use crate::libstdcxx::LocalVec;
use crate::link_translator::{translate, LinkVisitor};
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
use crate::lst::{KeyE, Lst};
use crate::object_converter::EmbeddedObjectConverter;
use crate::set::lnk_set::LnkSet;
use crate::table::columns::{
    find_backlink_column, find_or_add_backlink_column, get_opposite_column, get_opposite_table,
};
use crate::table::objects::create_object;

/// Whether each table that has the targets of a link column gets its backlink column only when there
/// is a link to it, because the column itself does not say which table it is.
fn has_untyped_links(col: i64) -> bool {
    matches!(col_type(col), CT_TYPEDLINK | CT_MIXED) || col_has(col, ATTR_DICTIONARY)
}

impl Obj {
    /// Throws nothing, but panics if `col` is not a backlink column of the table.
    fn check_backlink_column(&self, col: i64) {
        let table = self.unchecked_table();
        assert!(col_type(col) == CT_BACKLINK && table.leaf_ndx2colkey(col_idx(col) as usize) == col);
    }

    /// Runs `read` with the leaf of a backlink column, and the row of the object in it.
    fn with_backlinks<R>(&self, col: i64, read: impl FnOnce(Leaf, usize) -> R) -> R {
        self.check_backlink_column(col);
        self.refresh(); // Throws
        // SAFETY: the accessor is up to date, and the table has the column. This is its class.
        unsafe { self.with_leaf(Kind::Backlink, col_idx(col), read) } // Throws
    }

    /// As [`with_backlinks`](Self::with_backlinks), for a change.
    fn change_backlinks<R>(&self, col: i64, change: impl FnOnce(Leaf, usize) -> R) -> R {
        self.check_backlink_column(col);
        self.table().bump_content_version(); // Throws
        // SAFETY: the table has the column, and this is its class.
        unsafe { self.change_leaf(Kind::Backlink, col_idx(col), change) } // Throws
    }

    /// `get_backlink_cnt(ColKey)`: there are none for a null key.
    pub(crate) fn backlink_count_in(&self, col: i64) -> usize {
        if col == COL_NULL {
            return 0;
        }
        self.with_backlinks(col, |leaf, row| leaf.backlink_count(row)) // Throws
    }

    /// `get_backlink(ColKey, size_t)`. Panics if there are fewer backlinks.
    pub(crate) fn backlink(&self, col: i64, ndx: usize) -> i64 {
        self.table().check_column(col); // Throws
        self.with_backlinks(col, |leaf, row| leaf.backlink(row, ndx)) // Throws
    }

    /// The backlink column for a column of links, or a null key if it can have no link to this table.
    pub(crate) fn backlink_column_of(&self, origin: &Table, origin_col: i64) -> i64 {
        if has_untyped_links(origin_col) {
            find_backlink_column(self.table(), origin_col, origin.key()) // Throws
        } else {
            get_opposite_column(origin, origin_col)
        }
    }

    /// `get_backlink_count(const Table& origin, ColKey origin_col_key)`
    pub(crate) fn backlink_count_from(&self, origin: &Table, origin_col: i64) -> usize {
        self.checked_refresh(); // Throws
        if origin.key() == TABLE_KEY_NULL {
            return 0;
        }
        self.backlink_count_in(self.backlink_column_of(origin, origin_col)) // Throws
    }

    /// `get_backlink_count()`: from all columns.
    pub(crate) fn backlink_count(&self) -> usize {
        self.checked_refresh(); // Throws
        self.table().backlink_columns_by_leaf().map(|col| self.backlink_count_in(col)).sum() // Throws
    }

    /// `get_all_backlinks(ColKey)`
    pub(crate) fn all_backlinks(&self, col: i64) -> LocalVec<i64> {
        self.checked_refresh(); // Throws
        self.table().check_column(col); // Throws
        self.with_backlinks(col, |leaf, row| {
            let count = leaf.backlink_count(row);
            let mut keys = LocalVec::new();
            keys.reserve(count); // Throws
            (0..count).for_each(|ndx| keys.push(leaf.backlink(row, ndx))); // Throws
            keys
        }) // Throws
    }

    /// `has_backlinks(only_strong_links)`: only an embedded object has strong links to it.
    pub(crate) fn has_backlinks(&self, only_strong: bool) -> bool {
        let table = self.table(); // Throws
        (!only_strong || table.is_embedded())
            && table.backlink_columns_by_leaf().any(|col| self.backlink_count_in(col) != 0) // Throws
    }

    /// `add_backlink(ColKey, ObjKey)`
    pub(crate) fn add_backlink(&self, col: i64, origin_key: i64) {
        self.change_backlinks(col, |leaf, row| leaf.add_backlink(row, origin_key)) // Throws
    }

    /// `remove_one_backlink(ColKey, ObjKey)`: whether this was the last backlink in the column.
    pub(crate) fn remove_one_backlink(&self, col: i64, origin_key: i64) -> bool {
        self.change_backlinks(col, |leaf, row| leaf.remove_backlink(row, origin_key)) // Throws
    }

    /// The backlink column in the table of a target. One is added if there is none.
    fn target_backlink_column(&self, col: i64, target_table: &Table) -> i64 {
        let table = self.table(); // Throws
        if has_untyped_links(col) {
            find_or_add_backlink_column(target_table, col, table.key()) // Throws
        } else {
            get_opposite_column(table, col)
        }
    }

    /// The group of the table.
    fn group(&self) -> &Group {
        self.table().parent_group().expect("the table is in a group") // Throws
    }

    /// `set_backlink(ColKey, ObjLink)`: from the target of the link to this object. Throws if there is
    /// no such target. A null link has none.
    pub(crate) fn set_backlink(&self, col: i64, link: ObjLink) {
        if !link.truthy() {
            return;
        }
        let target_table = self.group().attached_table(link.table); // Throws
        let backlink_col = self.target_backlink_column(col, target_table); // Throws
        // The new column can be in this table.
        self.try_refresh();
        let target = tree_for(target_table, link.key).and_then(|tree| tree.find(link.key));
        let Some(target) = target else {
            throw_invalid_argument(code::KeyNotFound, b"Target object not found");
        };
        target.add_backlink(backlink_col, self.key); // Throws
    }

    /// `replace_backlink(ColKey, ObjLink old, ObjLink new, CascadeState&)`. The result is that of
    /// [`remove_backlink`](Self::remove_backlink).
    pub(crate) fn replace_backlink(&self, col: i64, old: ObjLink, new: ObjLink, state: &mut CascadeState) -> bool {
        let recurse = self.remove_backlink(col, old, state); // Throws
        self.set_backlink(col, new); // Throws
        recurse
    }

    /// `remove_backlink(ColKey, ObjLink, CascadeState&)`: from the target of the link to this object. A
    /// tombstone without backlinks is removed. If this is true, the objects in `state` must be removed.
    pub(crate) fn remove_backlink(&self, col: i64, link: ObjLink, state: &mut CascadeState) -> bool {
        if !link.truthy() {
            return false;
        }
        let target = self.group().object(link); // Throws
        let target_table = target.table(); // Throws
        let backlink_col = self.target_backlink_column(col, target_table); // Throws
        target.drop_backlink(backlink_col, self.key, target_table.is_embedded(), state) // Throws
    }

    /// Removes a backlink, and then this object if it is a tombstone without others. If this is true, the
    /// object is in `state` and must be removed.
    pub(crate) fn drop_backlink(&self, col: i64, origin_key: i64, is_strong: bool, state: &mut CascadeState) -> bool {
        let last_removed = self.remove_one_backlink(col, origin_key); // Throws
        if !key_unresolved(self.key) {
            return last_removed && state.enqueue(self, is_strong); // Throws
        }
        if last_removed && !self.has_backlinks(false) {
            self.tree().erase(self.key, state); // Throws
        }
        false
    }

    /// `nullify_link(ColKey, ObjLink)`: removes the link to a target that is about to go away.
    pub(crate) fn nullify_link(&self, col: i64, link: ObjLink) {
        translate(self, col, &mut LinkNullifier { target: link }); // Throws
        self.table().bump_content_version(); // Throws
    }

    /// `repl->nullify_link(table, col_key, m_key)`
    fn replicate_nullify(&self, col: i64) {
        let table = self.table(); // Throws
        if let Some(repl) = table.repl() {
            repl.nullify_link(table, col, self.key); // Throws
        }
    }

    /// `nullify_single_link<Mixed>(ColKey, Mixed)`: in a column with values of any type.
    ///
    /// # Safety
    /// The table must have such a column. If it has a link, it must be this one.
    pub(super) unsafe fn nullify_mixed(&self, col: i64, link: ObjLink) {
        // SAFETY: same contract.
        let value: Mixed = unsafe { self.field(col_idx(col)) }; // Throws
        match value.data_type() {
            data_type::TYPED_LINK => {
                // SAFETY: same contract. Null has no data.
                unsafe {
                    self.change_leaf(Kind::Mixed, col_idx(col), |leaf, row| leaf.set_mixed(row, Mixed::NULL)) // Throws
                };
                self.replicate_nullify(col); // Throws
            }
            data_type::DICTIONARY => {
                Dictionary::with_owner(self, col, |dictionary| dictionary.nullify(link)); // Throws
            }
            data_type::LIST => {
                LstMixed::with_owner(self, col, |list| list.nullify(link)); // Throws
            }
            _ => {}
        }
    }

    /// `assign_pk_and_backlinks(Obj&)`: takes the primary key and the backlinks of `other`.
    pub(crate) fn assign_pk_and_backlinks(&self, other: &Obj) {
        let table = self.table(); // Throws
        let primary_key_col = table.primary_key_col();
        if primary_key_col != COL_NULL {
            self.set_value(primary_key_col, other.value(primary_key_col), false); // Throws
        }
        let tombstone_count = || table.tombstones().map_or(0, ClusterTree::len);
        let old_count = tombstone_count();
        for col in table.backlink_columns_by_leaf() {
            // If `other` was a tombstone, it goes away with its last backlink.
            if tombstone_count() != old_count {
                break;
            }
            let origin_table = get_opposite_table(table, col); // Throws
            // SAFETY: the table is one of the group.
            let origin_table = unsafe { Table::from_ref(&origin_table) }; // Throws
            let origin_col = get_opposite_column(table, col);
            let keys = other.all_backlinks(col); // Throws
            if col_type(origin_col) == CT_LINK && !col_has(origin_col, ATTR_DICTIONARY | ATTR_SET) {
                // The links keep their number, so the element for them can move.
                // SAFETY: both objects are of this table, which has the column.
                unsafe {
                    self.set_int(col_idx(col), other.int_field(col_idx(col))); // Throws
                    other.set_int(col_idx(col), 0); // Throws
                }
            }
            for key in keys.iter() {
                let origin = origin_table.clusters.get(*key); // Throws
                translate(&origin, origin_col, &mut LinkReplacer { old: other, new: self }); // Throws
            }
        }
    }

    /// `handle_multiple_backlinks_during_schema_migration()`: for each link to this object, makes a copy
    /// that the link then goes to.
    pub(crate) fn handle_multiple_backlinks_during_schema_migration(&self) {
        let mut converter = EmbeddedObjectConverter::new();
        let table = self.table(); // Throws
        for col in table.backlink_columns_by_leaf() {
            let origin_table = get_opposite_table(table, col); // Throws
            // SAFETY: the table is one of the group.
            let origin_table = unsafe { Table::from_ref(&origin_table) }; // Throws
            let origin_col = get_opposite_column(table, col);
            let keys = self.all_backlinks(col); // Throws
            for key in keys.iter() {
                let copy = create_object(table, NULL_KEY, &StdVec::EMPTY); // Throws
                converter.track(self, &copy); // Throws
                let origin = origin_table.clusters.get(*key); // Throws
                translate(&origin, origin_col, &mut EmbeddedObjectLinkMigrator { old: self, new: copy }); // Throws
            }
            converter.process_pending(); // Throws
        }
    }
}

/// The tree of a table that has the object with this key, if the table has it.
pub(crate) fn tree_for(table: &Table, key: i64) -> Option<&ClusterTree> {
    if key_unresolved(key) { table.tombstones() } else { Some(&table.clusters) }
}

impl CascadeState {
    /// `enqueue_for_cascade(target, is_strong, true)`: adds an object that lost its last backlink in some
    /// column, if it must be removed. Returns whether it was added.
    fn enqueue(&mut self, target: &Obj, is_strong: bool) -> bool {
        if self.mode == MODE_NONE || (self.mode != MODE_ALL && !is_strong) {
            return false;
        }
        if target.has_backlinks(self.mode == MODE_STRONG) {
            return false;
        }
        self.to_be_deleted.push(ObjectKeys { table: target.table().key(), object: target.key }); // Throws
        true
    }
}

/// `LinkNullifier`: removes the link to `target`.
struct LinkNullifier {
    target: ObjLink,
}

impl LinkVisitor for LinkNullifier {
    fn list_of_links(&mut self, origin: &Obj, col: i64, _list: &LnkLst) {
        // The list with the unresolved links.
        Lst::<KeyE>::with_owner(origin, col, |list| list.nullify_link(self.target.key)) // Throws
    }
    fn list_of_mixed(&mut self, _origin: &Obj, _col: i64, list: &LstMixed) {
        list.nullify(self.target); // Throws
    }
    fn set_of_links(&mut self, origin: &Obj, col: i64, _set: &LnkSet) {
        // SAFETY: a key has no data.
        Set::<KeyE>::with_owner(origin, col, |set| unsafe { set.nullify(self.target.key) }) // Throws
    }
    fn set_of_mixed(&mut self, origin: &Obj, col: i64, _set: &Set<MixE>) {
        // SAFETY: a link has no data.
        Set::<MixE>::with_owner(origin, col, |set| unsafe { set.nullify(self.target.into()) }) // Throws
    }
    fn dictionary(&mut self, _origin: &Obj, _col: i64, dictionary: &Dictionary) {
        dictionary.nullify(self.target); // Throws
    }
    fn link_property(&mut self, origin: &Obj, col: i64) {
        // SAFETY: the table has the column, which has links. 0 is the null of the leaf.
        unsafe { origin.change_leaf(Kind::Key, col_idx(col), |leaf, row| leaf.array().set(row, 0)) }; // Throws
        origin.replicate_nullify(col); // Throws
    }
    fn mixed_property(&mut self, origin: &Obj, col: i64) {
        // SAFETY: the table has the column. The caller knows that it has the link.
        unsafe { origin.nullify_mixed(col, self.target) } // Throws
    }
}

/// `LinkReplacer`: a link to one object becomes a link to another one of the same table.
struct LinkReplacer<'a> {
    old: &'a Obj,
    new: &'a Obj,
}

/// `replace_in_linkset<T>(obj, col, target, replacement)`
///
/// # Safety
/// The data of the values must be readable.
unsafe fn replace_in_set<E: SetElem>(origin: &Obj, col: i64, old: E::V, new: E::V) {
    Set::<E>::with_owner(origin, col, |set| {
        // SAFETY: same contract.
        unsafe {
            set.erase(old); // Throws
            set.insert(new); // Throws
        }
    })
}

impl LinkVisitor for LinkReplacer<'_> {
    fn list_of_links(&mut self, origin: &Obj, col: i64, _list: &LnkLst) {
        LnkLst::with_owner(origin, col, |list| list.replace_link(self.old.key, self.new.key)) // Throws
    }
    fn list_of_mixed(&mut self, _origin: &Obj, _col: i64, list: &LstMixed) {
        list.replace_link(self.old.link(), self.new.link()); // Throws
    }
    fn set_of_links(&mut self, origin: &Obj, col: i64, _set: &LnkSet) {
        // SAFETY: a key has no data.
        unsafe { replace_in_set::<KeyE>(origin, col, self.old.key, self.new.key) } // Throws
    }
    fn set_of_mixed(&mut self, origin: &Obj, col: i64, _set: &Set<MixE>) {
        // SAFETY: a link has no data.
        unsafe { replace_in_set::<MixE>(origin, col, self.old.link().into(), self.new.link().into()) } // Throws
    }
    fn dictionary(&mut self, _origin: &Obj, _col: i64, dictionary: &Dictionary) {
        dictionary.replace_link(self.old.link(), self.new.link()); // Throws
    }
    fn link_property(&mut self, origin: &Obj, col: i64) {
        origin.checked_refresh(); // Throws
        origin.write_link_key(col, self.new.key); // Throws
        origin.replicate_set(col, mixed_key(self.new.key), false); // Throws
    }
    fn mixed_property(&mut self, origin: &Obj, col: i64) {
        let (old, new) = (self.old.link(), self.new.link()); // Throws
        match origin.value(col).data_type() {
            data_type::DICTIONARY => {
                Dictionary::with_owner(origin, col, |dictionary| dictionary.replace_link(old, new)); // Throws
            }
            data_type::LIST => {
                LstMixed::with_owner(origin, col, |list| list.replace_link(old, new)); // Throws
            }
            _ => origin.set_mixed(col, new.into(), false), // Throws
        }
    }
}

/// `EmbeddedObjectLinkMigrator`: a link to one object becomes a link to its copy. The members are those
/// that also change the backlinks.
struct EmbeddedObjectLinkMigrator<'a> {
    old: &'a Obj,
    new: Obj,
}

impl LinkVisitor for EmbeddedObjectLinkMigrator<'_> {
    fn list_of_links(&mut self, _origin: &Obj, _col: i64, list: &LnkLst) {
        list.set(list.find_first(self.old.key), self.new.key); // Throws
    }
    fn list_of_mixed(&mut self, _origin: &Obj, _col: i64, list: &LstMixed) {
        // SAFETY: a link has no data.
        unsafe { list.insert(list.find_first(self.old.link().into()), self.new.link().into()) } // Throws
    }
    fn set_of_links(&mut self, _origin: &Obj, _col: i64, _set: &LnkSet) {
        unreachable_code(1916)
    }
    fn set_of_mixed(&mut self, _origin: &Obj, _col: i64, set: &Set<MixE>) {
        // SAFETY: a link has no data.
        unsafe {
            set.erase(self.old.link().into()); // Throws
            set.insert(self.new.link().into()); // Throws
        }
    }
    fn dictionary(&mut self, _origin: &Obj, _col: i64, dictionary: &Dictionary) {
        // SAFETY: a link has no data. The dictionary has the key, so it does not move.
        unsafe {
            let ndx = dictionary.find_first(self.old.link().into()); // Throws
            let key = dictionary.get_key(ndx.unwrap_or(usize::MAX)); // Throws
            dictionary.insert(key, self.new.link().into()); // Throws
        }
    }
    fn link_property(&mut self, origin: &Obj, col: i64) {
        origin.set_link_key(col, self.new.key, false); // Throws
    }
    fn mixed_property(&mut self, origin: &Obj, col: i64) {
        origin.set_value(col, self.new.link().into(), false); // Throws
    }
}
