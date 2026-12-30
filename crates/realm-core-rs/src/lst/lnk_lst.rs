//! `LnkLst`: a `Lst<ObjKey>` that hides its unresolved links (collection/unresolved.rs).

use core::mem::offset_of;

use super::{list_to_json, KeyE, Lst, LstE};
use crate::abi::layout as L;
use crate::bpt::Tree;
use crate::collection::base::{Aggregate, CollectionBase, CollectionBaseImpl, ListBase, UpdateStatus};
use crate::collection::unresolved::{is_unresolved, Unresolved};
use crate::collection::{check_for_last_unresolved, out_of_bounds};
use crate::collection_parent::elem::Elem;
use crate::cxx::PendingException;
use crate::error_codes::code;
use crate::libstdcxx::StdVec;
use crate::obj::Obj;
use crate::obj_list::{ObjListClass, ObjListPart};
use crate::table::objects::{batch_erase_rows, create_linked_object, create_object, get_class_name};
use crate::table::Table;
use crate::terminate::terminate;
use crate::throw::{throw_format_in, Class};
use crate::to_string::{string_printable, OStream};
use crate::types::{data_type, FunctionRef, Mixed, ObjLink, TableRef};

const NULL_KEY: i64 = -1;

/// `LnkLst`: the accessor for a list of links to one table. It must stay in place, as a [`Lst`].
pub(crate) struct LnkLst {
    as_obj_list: ObjListPart<LnkLst>,
    unresolved: Unresolved,
    list: Lst<KeyE>,
}

/// Construction and the state of the accessor.
impl LnkLst {
    fn from_list(list: Lst<KeyE>) -> Self {
        LnkLst { as_obj_list: ObjListPart::new(), unresolved: Unresolved::new(), list }
    }

    /// `LnkLst()`: a list without an owner.
    pub(crate) fn empty() -> Self {
        Self::from_list(Lst::empty())
    }

    /// `LnkLst(owner, col_key)`
    pub(crate) fn of(owner: &Obj, col: i64) -> Self {
        Self::from_list(Lst::of(owner, col)) // Throws
    }

    /// `LnkLst(const LnkLst& other)`
    fn copy(&self) -> Self {
        let copy = Self::from_list(self.list.copy());
        copy.unresolved.copy_from(&self.unresolved); // Throws
        copy
    }

    /// Runs `f` with `obj.get_linklist(col_key)`.
    pub(crate) fn with_owner<R>(owner: &Obj, col: i64, f: impl FnOnce(&Self) -> R) -> R {
        let list = Self::of(owner, col); // Throws
        f(&list) // Throws
    }

    /// `&get_obj()`
    pub(crate) fn obj(&self) -> &Obj {
        self.list.base().obj()
    }

    /// `get_col_key()`
    pub(crate) fn col_key(&self) -> i64 {
        self.list.base().col_key()
    }

    /// `update_if_needed()`: of the list, and of the indices of the unresolved links.
    pub(super) fn update_if_needed(&self) -> UpdateStatus {
        let status = self.list.update_if_needed(); // Throws
        match status {
            UpdateStatus::Detached => self.unresolved.clear(),
            UpdateStatus::Updated => self.update_unresolved(), // Throws
            UpdateStatus::NoChange => {}
        }
        status
    }

    fn update_unresolved(&self) {
        // SAFETY: the tree is null or of this type.
        unsafe { self.unresolved.update(self.list.tree_ptr()) } // Throws
    }

    /// Runs `f` with `*get_target_table()`.
    fn with_target_table<R>(&self, f: impl FnOnce(&Table) -> R) -> R {
        let table = self.list.base().target_table(); // Throws
        // SAFETY: the target table is alive as long as the list is used.
        f(unsafe { Table::from_ref(&table) }) // Throws
    }
}

/// Reading.
impl LnkLst {
    /// `size()`
    pub(crate) fn len(&self) -> usize {
        self.update_if_needed(); // Throws
        self.list.len() - self.unresolved.len() // Throws
    }

    /// `get(ndx)`
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        let len = self.len(); // Throws
        if ndx >= len {
            out_of_bounds(self, c"get()", ndx, len)
        }
        self.list.tree().get(self.unresolved.to_real(ndx)) // Throws
    }

    /// `find_first(key)`: `npos` if the list does not have it.
    pub(crate) fn find_first(&self, key: i64) -> usize {
        if is_unresolved(key) {
            return usize::MAX;
        }
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        match unsafe { self.list.find_first(key) } {
            usize::MAX => usize::MAX,
            ndx => self.unresolved.to_virtual(ndx),
        }
    }

    /// `get_object(ndx)`
    pub(crate) fn object(&self, ndx: usize) -> Obj {
        let key = self.get(ndx); // Throws
        self.with_target_table(|table| table.clusters.get(key)) // Throws
    }
}

/// Changes.
impl LnkLst {
    /// Only [`create_and_insert`](Self::create_and_insert) and [`create_and_set`](Self::create_and_set)
    /// can make links to embedded objects.
    fn check_not_embedded(&self, key: i64) {
        // Throws
        if key == NULL_KEY || !self.with_target_table(|table| table.table_type() == L::Table_Type_Embedded) {
            return;
        }
        let pending = PendingException::new(L::Exception_SIZE);
        let property = string_printable(self.property_name()); // Throws
        let names = [string_printable(get_class_name(self.list.base().checked_table())), property]; // Throws
        let message = c"Cannot insert an already managed object into list of embedded objects '%1.%2'";
        throw_format_in(pending, Class::IllegalOperation, code::IllegalOperation, message, &names)
    }

    /// `set(ndx, key)`: gives the old key.
    pub(crate) fn set(&self, ndx: usize, key: i64) -> i64 {
        self.check_not_embedded(key); // Throws
        self.update_if_needed(); // Throws
        // SAFETY: a key has no data.
        unsafe { self.list.set(self.unresolved.to_real(ndx), key) } // Throws
    }

    /// `remove(ndx)`: gives the old key.
    pub(crate) fn remove(&self, ndx: usize) -> i64 {
        self.update_if_needed(); // Throws
        let old = self.list.remove(self.unresolved.to_real(ndx)); // Throws
        self.update_unresolved(); // Throws
        old
    }

    fn create_target(&self) -> Obj {
        // Throws
        self.with_target_table(|table| {
            if table.table_type() == L::Table_Type_Embedded {
                create_linked_object(table)
            } else {
                create_object(table, NULL_KEY, &StdVec::EMPTY)
            }
        })
    }

    /// `create_and_insert_linked_object(ndx)`. The index is one in the list with the unresolved links.
    pub(crate) fn create_and_insert(&self, ndx: usize) -> Obj {
        let object = self.create_target(); // Throws
        // SAFETY: a key has no data.
        unsafe { self.list.insert(ndx, object.key) }; // Throws
        object
    }

    /// `create_and_set_linked_object(ndx)`. The index is as for
    /// [`create_and_insert`](Self::create_and_insert).
    pub(crate) fn create_and_set(&self, ndx: usize) -> Obj {
        let object = self.create_target(); // Throws
        // SAFETY: a key has no data.
        unsafe { self.list.set(ndx, object.key) }; // Throws
        object
    }

    /// `remove_all_target_rows()`
    pub(crate) fn remove_all_target_rows(&self) {
        if self.list.base().is_attached() {
            self.update_if_needed(); // Throws
            // SAFETY: the tree is one of keys.
            self.with_target_table(|table| unsafe { batch_erase_rows(table, self.list.tree().as_ptr()) }) // Throws
        }
    }

    /// `replace_link(old_key, new_key)`. The backlinks stay as they are.
    pub(crate) fn replace_link(&self, old_key: i64, new_key: i64) {
        self.update_if_needed(); // Throws
        let tree: Tree<'_, KeyE> = self.list.tree();
        // SAFETY: a key has no data. The tree is one of keys.
        unsafe {
            let ndx = tree.find_first(old_key).expect("the list has the link"); // Throws
            if let Some(replication) = self.list.base().replication() {
                replication.list_set(&self.list, ndx, KeyE::to_mixed(new_key)); // Throws
            }
            tree.set(ndx, new_key); // Throws
            self.list.base().bump_content_version(); // Throws
            if !is_unresolved(new_key) {
                check_for_last_unresolved(tree.as_ptr()); // Throws
            } else if !is_unresolved(old_key) {
                self.list.set_has_unresolved(true);
            }
        }
    }
}

/// `REALM_TERMINATE("Not implemented yet")` at `line` of list.hpp.
#[cold]
fn not_implemented(line: i64) -> ! {
    // `__FILE__` as the oracle was compiled.
    const FILE: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/list.hpp\0");
    // SAFETY: the message and `FILE` end with a NUL, and the list of values is empty.
    unsafe { terminate(c"Not implemented yet".as_ptr().cast(), FILE.as_ptr(), line, &mut [0, 0]) }
}

impl CollectionBase for LnkLst {
    fn state(&self) -> &CollectionBaseImpl {
        self.list.base()
    }

    fn len(&self) -> usize {
        self.len()
    }

    /// A typed link to the target table.
    fn get_any(&self, ndx: usize) -> Mixed {
        self.update_if_needed(); // Throws
        let key = self.list.get(self.unresolved.to_real(ndx)); // Throws
        Mixed::from_link(ObjLink::new(key, self.with_target_table(Table::key))) // Throws
    }

    fn sort(&self, _indices: &mut StdVec<usize>, _ascending: bool) {
        not_implemented(1244)
    }

    fn distinct(&self, _indices: &mut StdVec<usize>, _order: Option<bool>) {
        not_implemented(1251)
    }

    unsafe fn find_any(&self, value: Mixed) -> usize {
        if value.is_null() {
            return self.find_first(NULL_KEY); // Throws
        }
        if value.is_type(data_type::LINK) {
            return self.find_first(value.int_val()); // Throws
        }
        // Throws
        if value.is_type(data_type::TYPED_LINK) && value.link().table == self.with_target_table(Table::key) {
            return self.find_first(value.link().key); // Throws
        }
        usize::MAX
    }

    fn aggregate(&self, kind: Aggregate) -> Option<Mixed> {
        not_implemented([1214, 1220, 1226, 1232][kind as usize]) // Throws
    }
    fn clear(&self) {
        self.list.clear(); // Throws
        self.unresolved.clear();
    }

    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }

    unsafe fn to_json(&self, out: &mut OStream, mode: i32, print_link: FunctionRef) {
        // SAFETY: same contract.
        unsafe { list_to_json(&self.list, out, mode, print_link) }
    }

    /// The indices of the unresolved links are not those of the new content then.
    fn has_changed(&self) -> bool {
        self.list.has_changed()
    }

    fn clone_as_obj_list(&self) -> *mut u8 {
        self.clone_list().into_obj_list() // Throws
    }

    fn as_list(&self) -> Option<&dyn ListBase> {
        Some(self)
    }

    fn as_link_list(&self) -> Option<&LnkLst> {
        Some(self)
    }
}

/// These update the indices first, and then change the inner list at the real ones.
impl ListBase for LnkLst {
    unsafe fn insert_any(&self, ndx: usize, value: Mixed) {
        self.update_if_needed(); // Throws
        // SAFETY: same contract.
        unsafe { self.list.insert(self.unresolved.to_real(ndx), self.list.value_of(&value)) } // Throws
    }

    unsafe fn set_any(&self, ndx: usize, value: Mixed) {
        self.update_if_needed(); // Throws
        // SAFETY: same contract.
        unsafe { self.list.set(self.unresolved.to_real(ndx), self.list.value_of(&value)) }; // Throws
    }

    fn remove_range(&self, from: usize, to: usize) {
        self.update_if_needed(); // Throws
        self.list.remove_range(self.unresolved.to_real(from), self.unresolved.to_real(to)); // Throws
        self.update_unresolved(); // Throws
    }

    fn move_element(&self, from: usize, to: usize) {
        self.update_if_needed(); // Throws
        self.list.move_element(self.unresolved.to_real(from), self.unresolved.to_real(to)) // Throws
    }

    fn data_type(&self) -> i32 {
        KeyE::DATA_TYPE
    }
}

// SAFETY: this is the offset of that part.
unsafe impl ObjListClass for LnkLst {
    const OBJ_LIST: usize = offset_of!(LnkLst, as_obj_list);

    fn len(&self) -> usize {
        self.len()
    }

    fn target_table(&self) -> TableRef {
        self.list.base().target_table() // Throws
    }

    fn key(&self, ndx: usize) -> i64 {
        self.get(ndx)
    }

    fn object(&self, ndx: usize) -> Obj {
        self.object(ndx)
    }

    fn sync_if_needed(&self) {
        self.update_if_needed(); // Throws
    }

    fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>) {
        if self.is_attached() {
            let table = self.obj().table(); // Throws
            versions.push([table.key().into(), table.content_version()]); // Throws
        }
    }

    fn clone_list(&self) -> Self {
        self.update_if_needed(); // Throws
        self.copy() // Throws
    }

    fn owning_obj(&self) -> Obj {
        self.obj().clone()
    }

    fn owning_col_key(&self) -> i64 {
        self.col_key()
    }
}
