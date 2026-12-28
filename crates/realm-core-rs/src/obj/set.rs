//! The setters of `Obj`.
//!
//! Each does what C++ does in the same order: update the accessor, check the column and the value,
//! change the search index, write the leaf, then tell the replication.

use super::backlinks::tree_for;
use super::get::{column_kind, LinkKey};
use super::*;
use crate::abi::array::{stack_array, ArrayPtr};
use crate::cluster::leaf::Leaf;
use crate::collection::base::CollectionType;
use crate::collection_parent::generate_key;
use crate::dictionary::Dictionary;
use crate::index_string::handle::Index;
use crate::lst::mixed::LstMixed;
use crate::table::columns::remove_recursive;
use crate::table::objects::{create_linked_object, create_object};
use crate::throw::make_and_drop;
use crate::to_string::string_printable;

/// The largest string and binary that can be stored.
const MAX_STRING_LEN: usize = 0xFF_FFEF;
const MAX_BINARY_LEN: usize = 0xFF_FFF0;

/// The name that messages have for a type of column.
fn column_type_name(column_type: u64) -> &'static [u8] {
    match column_type {
        CT_INT => b"col_type_Int",
        CT_BOOL => b"col_type_Bool",
        CT_FLOAT => b"col_type_Float",
        CT_DOUBLE => b"col_type_Double",
        CT_STRING => b"col_type_String",
        CT_BINARY => b"col_type_Binary",
        CT_TIMESTAMP => b"col_type_Timestamp",
        CT_DECIMAL => b"col_type_Decimal",
        CT_OBJECTID => b"col_type_ObjectId",
        CT_UUID => b"col_type_UUID",
        _ => unreachable!("not a type of `set_field`"),
    }
}

impl Obj {
    /// Runs `change` with the leaf of a column and the row of the object in it. Then the accessor and
    /// the parents get the ref of the cluster, which is another one if it was in the file.
    ///
    /// # Safety
    /// The table must have a column with this index, and `kind` must be a class that can read and
    /// write the leaves of the column. `change` must leave the size of the leaf as it is.
    pub(super) unsafe fn change_leaf<R>(
        &self,
        kind: Kind,
        idx: u32,
        change: impl FnOnce(Leaf, usize) -> R,
    ) -> R {
        self.refresh(); // Throws
        let table = self.table(); // Throws
        // SAFETY: the allocator of the table lives as long as the table.
        let mut fallback = unsafe { stack_array(table.allocator()) };
        let mut buf = LeafBuf::new();
        // SAFETY: same contract. The arrays stay in place. The memory is that of the cluster of the
        // object, which has a slot for the column.
        unsafe {
            let fields = ArrayPtr(self.tree().fields_accessor(fallback.ptr(), self.mem.get()));
            let leaf = buf.construct(kind, table.allocator());
            leaf.set_parent(fields.0.add(L::Array_ARRAYPARENT_BASE), idx as usize + 1);
            leaf.set_spec(&table.clusters, idx as usize);
            leaf.init_from_parent();
            let result = change(leaf, self.row.get()); // Throws
            self.sync(fields); // Throws
            result
        }
    }

    /// `sync(arr)`: stores the ref that the cluster has now.
    ///
    /// # Safety
    /// `fields` must be the array of the cluster of this object.
    unsafe fn sync(&self, fields: ArrayPtr) {
        // SAFETY: same contract.
        unsafe {
            let r#ref = fields.r#ref();
            if fields.0.add(L::Array_m_missing_parent_update).cast::<bool>().read() {
                self.tree().update_ref_in_parent(self.key, r#ref); // Throws
            }
            if self.mem.get().r#ref != r#ref {
                self.mem.set(fields.get_mem());
                self.storage_version.set(self.unchecked_table().storage_version());
            }
        }
    }

    /// `m_table->get_search_index(col_key)`. Throws if the table does not have the column.
    fn search_index(&self, col: i64) -> Option<Index<'_>> {
        let table = self.table(); // Throws
        table.check_column(col); // Throws
        table.index(col_idx(col) as usize)
    }

    /// `index->set(m_key, value)`, unless the object is a tombstone.
    fn set_in_index(&self, col: i64, value: &Mixed) {
        if let Some(index) = self.search_index(col).filter(|_| !key_unresolved(self.key)) {
            index.set(self.key, value); // Throws
        }
    }

    /// `repl->set(table, col_key, m_key, value, instr)`
    pub(super) fn replicate_set(&self, col: i64, value: Mixed, is_default: bool) {
        let table = self.table(); // Throws
        if let Some(repl) = table.repl() {
            // SAFETY: the data of a value is readable.
            unsafe { repl.set_or_default(table, col, self.key, value, is_default) } // Throws
        }
    }

    /// Updates the accessor, and throws if the table does not have the column.
    fn check_can_set(&self, col: i64) {
        self.checked_refresh(); // Throws
        self.table().check_column(col); // Throws
    }

    /// Stores a value in a column that is not a collection. The value must be null or of the type of
    /// the column, which must not be one of links or of values of any type.
    fn write_field(&self, col: i64, kind: Kind, value: Mixed, is_default: bool) {
        assert!(!col_has(col, ATTR_COLLECTION));
        self.set_in_index(col, &value); // Throws
        self.table().bump_content_version();
        // SAFETY: the table has the column, whose key says the class. The value is of its type.
        unsafe { self.change_leaf(kind, col_idx(col), |leaf, row| leaf.set_value(row, &value)) }; // Throws
        self.replicate_set(col, value, is_default); // Throws
    }

    /// `set<T>(ColKey, T, bool)` for a type of column without links. The value must be null or of the
    /// type. Throws if the column is not of the type, or cannot be null.
    pub(super) fn set_field(&self, col: i64, column_type: u64, value: Mixed, is_default: bool) {
        assert!(value.is_null() || value.data_type() == column_type as i32);
        self.check_can_set(col); // Throws
        if col_type(col) != column_type {
            let name = pb(column_type_name(column_type));
            throw_invalid_argument_fmt(code::TypeMismatch, c"Property not a %1", &[name]);
        }
        if value.is_null() && !col_has(col, ATTR_NULLABLE) {
            self.throw_not_nullable(col);
        }
        let len = value.w[1] as usize;
        if value.is_type(data_type::STRING) && len > MAX_STRING_LEN {
            throw_logic_error(code::LimitExceeded, b"String too big");
        }
        if value.is_type(data_type::BINARY) && len > MAX_BINARY_LEN {
            throw_logic_error(code::LimitExceeded, b"Binary too big");
        }
        let kind = column_kind(col).expect("this type has a class");
        self.write_field(col, kind, value, is_default); // Throws
    }

    /// `set<Mixed>(ColKey, Mixed, bool)`
    pub(crate) fn set_mixed(&self, col: i64, value: Mixed, is_default: bool) {
        self.check_can_set(col); // Throws
        if col_type(col) != CT_MIXED {
            throw_invalid_argument(code::TypeMismatch, b"Property not a Mixed");
        }
        if value.is_null() && !col_has(col, ATTR_NULLABLE) {
            self.throw_not_nullable(col);
        }
        if value.is_type(data_type::LINK) {
            throw_invalid_argument(code::TypeMismatch, b"Link must be fully qualified");
        }
        assert!(!col_has(col, ATTR_COLLECTION));
        let table = self.table(); // Throws
        let mut state = CascadeState::new(MODE_STRONG);
        let mut recurse = false;
        // SAFETY: the accessor is up to date, and the table has the column.
        let old: Mixed = unsafe { self.current_field(col_idx(col)) }; // Throws
        // SAFETY: the data of both values is readable.
        let is_same = || unsafe { crate::mixed::compare(&value, &old) == 0 };
        if value.m_type != old.m_type || !is_same() {
            recurse = match old.data_type() {
                data_type::TYPED_LINK => self.remove_backlink(col, old.link(), &mut state), // Throws
                data_type::DICTIONARY => {
                    Dictionary::with_owner(self, col, |dictionary| dictionary.remove_backlinks(&mut state)) // Throws
                }
                data_type::LIST => LstMixed::with_owner(self, col, |list| list.remove_backlinks(&mut state)), // Throws
                _ => false,
            };
            if value.is_type(data_type::TYPED_LINK) {
                if table.is_asymmetric() {
                    throw_illegal_operation(b"Links not allowed in asymmetric tables");
                }
                table.parent_group().expect("the table is in a group").validate(value.link()); // Throws
                self.set_backlink(col, value.link()); // Throws
            }
            let indexed = if value.is_unresolved_link() { Mixed::NULL } else { value };
            self.set_in_index(col, &indexed); // Throws
            table.bump_content_version();
            // SAFETY: the table has the column.
            unsafe {
                self.change_leaf(Kind::Mixed, col_idx(col), |leaf, row| {
                    leaf.set_mixed(row, value); // Throws
                    if value.is_type(data_type::DICTIONARY) || value.is_type(data_type::LIST) {
                        // The nested collection has a key, so that others can see if it is replaced.
                        leaf.set_key(row, generate_key(0x10)); // Throws
                    }
                }) // Throws
            };
        }
        self.replicate_set(col, value, is_default); // Throws
        if recurse {
            remove_recursive(table, &mut state); // Throws
        }
    }

    /// `set_any(ColKey, Mixed, bool)`. The value must be null or of the type of the column.
    pub(crate) fn set_value(&self, col: i64, value: Mixed, is_default: bool) {
        if value.is_null() {
            return self.set_null(col, is_default); // Throws
        }
        match col_type(col) {
            CT_MIXED => self.set_mixed(col, value, is_default), // Throws
            CT_LINK => self.set_link_key(col, value.int_val(), is_default), // Throws
            CT_TYPEDLINK => self.set_typed_link(col, value.link(), is_default), // Throws
            column_type if column_kind(col).is_some() => {
                // As in C++, a value of another type is read as one of this type. But then it has no
                // data that it points to.
                let has_data = |data_type| matches!(data_type, data_type::STRING | data_type::BINARY);
                assert!(has_data(value.data_type()) || !has_data(column_type as i32));
                let value = Mixed::new(column_type as i32, value.w);
                self.set_field(col, column_type, value, is_default) // Throws
            }
            _ => {}
        }
    }

    /// `add_int(ColKey, int64_t)`. Throws if there is no integer.
    pub(crate) fn add_int(&self, col: i64, value: i64) {
        self.check_can_set(col); // Throws
        let table = self.table(); // Throws
        table.bump_content_version();
        let index = self.search_index(col); // Throws
        // The value after the addition.
        let add = |old: i64| {
            let new = old.wrapping_add(value);
            if let Some(index) = index {
                index.set(self.key, &Mixed::from_int(new)); // Throws
            }
            new
        };
        let is_nullable = col_has(col, ATTR_NULLABLE);
        assert!(!col_has(col, ATTR_COLLECTION));
        // SAFETY: the table has the column, whose key says the class.
        unsafe {
            match col_type(col) {
                CT_MIXED => self.change_leaf(Kind::Mixed, col_idx(col), |leaf, row| {
                    let old = leaf.get_mixed(row);
                    if !old.is_type(data_type::INT) {
                        throw_illegal_operation(b"Value not an int");
                    }
                    leaf.set_mixed(row, Mixed::from_int(add(old.int_val()))); // Throws
                }),
                CT_INT if is_nullable => self.change_leaf(Kind::IntNull, col_idx(col), |leaf, row| {
                    let old = leaf.nullable_ints().get(row);
                    let old = old.unwrap_or_else(|| throw_illegal_operation(b"No prior value"));
                    leaf.nullable_ints().set(row, Some(add(old))); // Throws
                }),
                CT_INT => self.change_leaf(Kind::Int, col_idx(col), |leaf, row| {
                    let old = leaf.array().get(row);
                    leaf.array().set(row, add(old)); // Throws
                }),
                _ => throw_illegal_operation(b"Property not an int"),
            } // Throws
        }
        if let Some(repl) = table.repl() {
            repl.add_int(table, col, self.key, value); // Throws
        }
    }

    /// Stores the key of a link, or [`NULL_KEY`]. The backlinks do not change.
    pub(super) fn write_link_key(&self, col: i64, key: i64) {
        assert!(col_type(col) == CT_LINK && !col_has(col, ATTR_COLLECTION));
        self.refresh(); // Throws
        self.table().bump_content_version();
        // SAFETY: the table has the column. The leaf has the key plus one, so that 0 is null.
        unsafe {
            self.change_leaf(Kind::Key, col_idx(col), |leaf, row| leaf.array().set(row, key.wrapping_add(1))) // Throws
        }
    }

    /// `set<ObjKey>(ColKey, ObjKey, bool)`: a link, or none for [`NULL_KEY`].
    pub(crate) fn set_link_key(&self, col: i64, target_key: i64, is_default: bool) {
        self.check_can_set(col); // Throws
        if col_type(col) != CT_LINK {
            throw_invalid_argument(code::TypeMismatch, b"Property not a link");
        }
        let target = self.target_table(col); // Throws
        // SAFETY: the table is one of the group.
        let target = unsafe { Table::from_ref(&target) }; // Throws
        let target_table_key = target.key();
        if target_key != NULL_KEY {
            if !tree_for(target, target_key).is_some_and(|tree| tree.contains(target_key)) {
                // C++ makes this exception, but does not throw it.
                make_and_drop(Class::InvalidArgument, code::KeyNotFound, b"Invalid object key"); // Throws
            }
            if target.is_embedded() {
                let name = string_printable(self.table().column_name(col));
                throw_illegal_operation_fmt(c"Setting not allowed on embedded object: %1", &[name]);
            }
        }
        // SAFETY: the accessor is up to date, and the table has the column.
        let LinkKey(old_key) = unsafe { self.current_field(col_idx(col)) }; // Throws
        let mut state = CascadeState::new(MODE_STRONG);
        let mut recurse = false;
        if target_key != old_key {
            let [old, new] = [old_key, target_key].map(|key| ObjLink::new(key, target_table_key));
            recurse = self.replace_backlink(col, old, new, &mut state); // Throws
            self.write_link_key(col, target_key); // Throws
        }
        self.replicate_set(col, mixed_key(target_key), is_default); // Throws
        if recurse {
            remove_recursive(target, &mut state); // Throws
        }
    }

    /// `set<ObjLink>(ColKey, ObjLink, bool)`
    pub(super) fn set_typed_link(&self, col: i64, target: ObjLink, is_default: bool) {
        self.check_can_set(col); // Throws
        if col_type(col) != CT_TYPEDLINK {
            throw_invalid_argument(code::TypeMismatch, b"Property not a typed link");
        }
        assert!(!col_has(col, ATTR_COLLECTION));
        let table = self.table(); // Throws
        table.parent_group().expect("the table is in a group").validate(target); // Throws
        // SAFETY: the table has the column.
        let old: ObjLink = unsafe { self.field(col_idx(col)) }; // Throws
        let mut state = CascadeState::new(if key_unresolved(old.key) { MODE_ALL } else { MODE_STRONG });
        let mut recurse = false;
        if target != old {
            recurse = self.replace_backlink(col, old, target, &mut state); // Throws
            self.refresh(); // Throws
            table.bump_content_version();
            // SAFETY: the table has the column.
            unsafe {
                self.change_leaf(Kind::TypedLink, col_idx(col), |leaf, row| {
                    leaf.array().set(2 * row, (i64::from(target.table) + 1) & 0x7fff_ffff); // Throws
                    leaf.array().set(2 * row + 1, target.key.wrapping_add(1)); // Throws
                }) // Throws
            }
        }
        self.replicate_set(col, target.into(), is_default); // Throws
        if recurse {
            remove_recursive(table, &mut state); // Throws
        }
    }

    /// `create_and_set_linked_object(ColKey, bool)`
    pub(crate) fn create_and_set_linked(&self, col: i64, is_default: bool) -> Obj {
        self.check_can_set(col); // Throws
        if col_type(col) != CT_LINK {
            throw_invalid_argument(code::TypeMismatch, b"Property not a link type");
        }
        let target = self.target_table(col); // Throws
        // SAFETY: the table is one of the group.
        let target = unsafe { Table::from_ref(&target) }; // Throws
        let created = if target.is_embedded() {
            create_linked_object(target) // Throws
        } else {
            create_object(target, NULL_KEY, &StdVec::EMPTY) // Throws
        };
        let old_key = self.link_key(col); // Throws
        if old_key != NULL_KEY && target.is_embedded() {
            self.replicate_set(col, Mixed::NULL, is_default); // Throws
        }
        let mut state = CascadeState::new(MODE_STRONG);
        let [old, new] = [old_key, created.key].map(|key| ObjLink::new(key, target.key()));
        let recurse = self.replace_backlink(col, old, new, &mut state); // Throws
        self.write_link_key(col, created.key); // Throws
        self.replicate_set(col, mixed_key(created.key), is_default); // Throws
        if recurse {
            remove_recursive(target, &mut state); // Throws
        }
        created
    }

    /// `set_int(ColKey::Idx, int64_t)`: what the leaf has, without anything else that a setter does.
    ///
    /// # Safety
    /// The table must have a column with this index that has integers, links, backlinks or
    /// collections, and is not a nullable one of integers. The value must be good for it.
    pub(super) unsafe fn set_int(&self, idx: u32, value: i64) {
        self.checked_refresh(); // Throws
        self.table().bump_content_version();
        // SAFETY: same contract. All these leaves are arrays of integers.
        unsafe { self.change_leaf(Kind::Int, idx, |leaf, row| leaf.array().set(row, value)) } // Throws
    }

    /// `set_ref(ColKey::Idx, ref_type, CollectionType)`: as [`set_int`](Self::set_int), for a collection as the
    /// value.
    ///
    /// # Safety
    /// The table must have a column with this index that has values of any type. `ref` must be 0 or that of
    /// such a collection.
    pub(super) unsafe fn set_ref(&self, idx: u32, r#ref: usize, collection_type: CollectionType) {
        self.checked_refresh(); // Throws
        self.table().bump_content_version();
        // SAFETY: same contract.
        unsafe {
            self.change_leaf(Kind::Mixed, idx, |leaf, row| leaf.set_mixed(row, collection_type.mixed(r#ref))) // Throws
        }
    }

    /// `do_set_null<T>(ColKey)`
    pub(super) fn write_null(&self, col: i64, kind: Kind) {
        assert!(col_has(col, ATTR_NULLABLE) && column_kind(col) == Some(kind));
        self.table().check_column(col); // Throws
        self.table().bump_content_version();
        // SAFETY: the table has the column, and this is its class.
        unsafe { self.change_leaf(kind, col_idx(col), |leaf, row| leaf.set_value(row, &Mixed::NULL)) } // Throws
    }

    /// `set_null(ColKey, bool)`
    pub(super) fn set_null(&self, col: i64, is_default: bool) {
        match col_type(col) {
            CT_LINK => return self.set_link_key(col, NULL_KEY, is_default), // Throws
            CT_MIXED => return self.set_mixed(col, Mixed::NULL, is_default), // Throws
            _ => {}
        }
        if !col_has(col, ATTR_NULLABLE) {
            self.throw_not_nullable(col);
        }
        self.checked_refresh(); // Throws
        match column_kind(col) {
            Some(kind) if kind != Kind::TypedLink => self.write_field(col, kind, Mixed::NULL, is_default), // Throws
            _ => unreachable_code(2366),
        }
    }

    /// `set_collection(ColKey, CollectionType)`: an empty list or dictionary as the value, if the
    /// column is not one of such collections.
    pub(crate) fn set_collection(&self, col: i64, collection_type: CollectionType) {
        match collection_type {
            CollectionType::Dictionary if col_has(col, ATTR_DICTIONARY) => {}
            CollectionType::List if col_has(col, ATTR_LIST) => {}
            CollectionType::Set => throw_illegal_operation(b"Set nested in Mixed is not supported"),
            _ => self.set_mixed(col, collection_type.mixed(0), false), // Throws
        }
    }

    /// `get_collection_ref(StableIndex, CollectionType)`. Throws if the index has no such collection.
    ///
    /// # Safety
    /// The index must be from [`build_index`](Self::build_index), for an object of this table.
    pub(crate) unsafe fn collection_ref(&self, index: u64, collection_type: CollectionType) -> usize {
        // SAFETY: same contract.
        unsafe {
            if si_is_collection(index) {
                return self.int_field(si_index(index)) as usize; // Throws
            }
            if !self.check_index(index) {
                throw_stale_accessor(b"This collection is no more");
            }
            let value = self.mixed_field(si_index(index)); // Throws
            if !value.is_type(collection_type.data_type()) {
                collection_type.throw_not_this();
            }
            value.w[0] as usize
        }
    }

    /// `check_collection_ref(StableIndex, CollectionType)`: whether the index has such a collection.
    ///
    /// # Safety
    /// As for [`collection_ref`](Self::collection_ref).
    pub(crate) unsafe fn has_collection(&self, index: u64, collection_type: CollectionType) -> bool {
        // SAFETY: same contract.
        unsafe {
            si_is_collection(index)
                || self.check_index(index)
                    && self.mixed_field(si_index(index)).is_type(collection_type.data_type())
        }
    }

    /// `set_collection_ref(StableIndex, ref_type, CollectionType)`
    ///
    /// # Safety
    /// As for [`collection_ref`](Self::collection_ref). `ref` must be 0 or that of such a collection.
    pub(crate) unsafe fn set_collection_ref(&self, index: u64, r#ref: usize, collection_type: CollectionType) {
        let idx = si_index(index);
        // SAFETY: same contract.
        unsafe {
            if si_is_collection(index) {
                return self.set_int(idx, r#ref as i64); // Throws
            }
            self.set_ref(idx, r#ref, collection_type) // Throws
        }
    }
}
