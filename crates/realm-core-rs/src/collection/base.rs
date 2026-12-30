//! What lists, sets and dictionaries share: the traits [`CollectionBase`], [`ListBase`] and [`SetBase`], and the
//! state of an accessor. The state says which column or element of which object the collection is, and when the
//! accessor was last brought up to date.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{offset_of, ManuallyDrop};
use core::ptr::{null_mut, NonNull};
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::abi::array::{ArrayParent, ParentMethods};
use crate::abi::layout as L;
use crate::bplustree::TreeRef;
use crate::bplustree::base_init_from_ref as bptree_init_from_ref;
use crate::bpt::{construct_tree, Bpt, Tree};
use crate::collection_parent::set_t::Pair;
use crate::cxx::{operator_delete, operator_new};
use crate::error::attempt;
use crate::db::p_bytes;
use crate::dictionary::Dictionary;
use crate::error_codes::code;
use crate::libstdcxx::LocalVec;
use crate::lst::lnk_lst::LnkLst;
use crate::lst::mixed::LstMixed;
pub(crate) use crate::obj::UpdateStatus;
use crate::obj::{build_index, get_alloc as obj_get_alloc, get_target_table, CascadeState, Obj};
use crate::obj_list::ObjList;
use crate::path_element::{FullPath, Path, PathElement};
use crate::replication::Replication;
use crate::set::lnk_set::LnkSet;
use crate::table::Table;
use crate::throw::{throw, throw_format, Class};
use crate::to_string::OStream;
use crate::transact_log::StableIndex;
use crate::dictionary::json::LinkPrinter;
use crate::types::{Mixed, ObjLink, StringData, TableRef};

/// The attribute bit of a `ColKey` for a nullable column.
const COL_NULLABLE: i64 = 1 << 26;

/// `CollectionType`
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CollectionType {
    List = L::CollectionType_List,
    Set = L::CollectionType_Set,
    Dictionary = L::CollectionType_Dictionary,
}

impl CollectionType {
    /// The type of a `Mixed` that is such a collection.
    pub(crate) const fn data_type(self) -> i32 {
        self as i32
    }

    /// `Mixed(ref, type)`
    pub(crate) const fn mixed(self, r#ref: usize) -> Mixed {
        Mixed::new(self.data_type(), [r#ref as u64, 0])
    }

    /// `throw IllegalOperation(util::format("Not a %1", type))`
    #[cold]
    pub(crate) fn throw_not_this(self) -> ! {
        throw_format(Class::IllegalOperation, code::IllegalOperation, c"Not a %1", &[p_bytes(self.name())])
    }

    /// What `operator<<` writes.
    pub(crate) const fn name(self) -> &'static [u8] {
        match self {
            Self::List => b"list",
            Self::Set => b"set",
            Self::Dictionary => b"dictionary",
        }
    }
}

/// Something to compute from the values of a collection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Aggregate {
    Min,
    Max,
    Sum,
    Avg,
}

/// A collection that several can own.
pub(crate) type CollectionPtr = Arc<dyn CollectionBase>;

#[cold]
fn throw_not_legal(message: &[u8]) -> ! {
    throw(Class::IllegalOperation, code::IllegalOperation, message)
}

/// Any list, set or dictionary. The owner of a collection is alive for as long as the collection is used, if it has
/// one.
pub(crate) trait CollectionBase {
    fn state(&self) -> &CollectionBaseImpl;

    /// `size()`
    fn len(&self) -> usize;

    /// `get_any(ndx)`
    fn get_any(&self, ndx: usize) -> Mixed;

    /// `find_any(value)`: the index of the first element that is equal, or `usize::MAX`.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable.
    unsafe fn find_any(&self, value: Mixed) -> usize;

    /// `min()`, `max()`, `sum()` or `avg()`: `None` if the type of the elements does not have that, and null if there
    /// is nothing to compute it from.
    fn aggregate(&self, kind: Aggregate) -> Option<Mixed>;

    /// `clear()`
    fn clear(&self);

    /// `update_if_needed()`
    fn update_if_needed(&self) -> UpdateStatus;

    /// `to_json(out, mode, fn)`. `print_link` writes the links.
    fn to_json(&self, _out: &mut OStream, _mode: i32, _print_link: LinkPrinter<'_>) {}

    /// `insert_collection(element, type)`
    fn insert_collection(&self, _element: &PathElement, _collection_type: CollectionType) {
        throw_not_legal(b"insert_collection is not legal on this collection type")
    }

    /// `set_collection(element, type)`
    fn set_collection(&self, _element: &PathElement, _collection_type: CollectionType) {
        throw_not_legal(b"set_collection is not legal on this collection type")
    }

    /// `get_dictionary(element)`: the [`Dictionary`] that this element is.
    fn dictionary_at(&self, _element: &PathElement) -> CollectionPtr {
        throw_not_legal(b"get_dictionary for this collection is not allowed")
    }

    /// `get_list(element)`: the [`LstMixed`] that this element is.
    fn list_at(&self, _element: &PathElement) -> CollectionPtr {
        throw_not_legal(b"get_list for this collection is not allowed")
    }

    /// `get_path_element(ndx)`: calls `f` with the element of a path for this index.
    fn with_path_element(&self, ndx: usize, f: &mut dyn FnMut(&PathElement)) {
        f(&PathElement::index(ndx)) // Throws
    }

    /// `translate_index(ndx)`: the index that is stored for this one.
    fn translate_index(&self, ndx: usize) -> usize {
        ndx
    }

    /// `clone_as_obj_list()`: a copy as a list of objects, or `None` if the elements are not links.
    fn clone_as_obj_list(&self) -> Option<Box<dyn ObjList>> {
        None
    }

    fn as_list(&self) -> Option<&dyn ListBase> {
        None
    }

    fn as_list_of_mixed(&self) -> Option<&LstMixed> {
        None
    }

    fn as_link_list(&self) -> Option<&LnkLst> {
        None
    }

    fn as_set(&self) -> Option<&dyn SetBase> {
        None
    }

    fn as_link_set(&self) -> Option<&LnkSet> {
        None
    }

    fn as_dictionary(&self) -> Option<&Dictionary> {
        None
    }

    /// `get_collection_type()`
    fn collection_type(&self) -> CollectionType {
        self.state().kind
    }

    /// `get_col_key()`
    fn col_key(&self) -> i64 {
        self.state().col_key
    }

    /// `has_changed()`: whether it was changed since the last call.
    fn has_changed(&self) -> bool {
        self.state().has_changed(|| {
            self.update_if_needed(); // Throws
        })
    }

    /// `is_attached()`: whether the object still exists, and has the collection.
    fn is_attached(&self) -> bool {
        self.state().is_attached()
    }

    /// `get_short_path()`: where the collection is in its object.
    fn short_path(&self) -> Path {
        self.state().short_path() // Throws
    }

    /// `get_stable_path()`: as [`short_path`](Self::short_path), with indices that do not change.
    fn stable_path(&self) -> LocalVec<StableIndex> {
        self.state().stable_path() // Throws
    }

    /// `get_obj()`: a copy of the object of the owner. It has no table if there is no owner.
    fn obj(&self) -> Obj {
        self.state().obj.clone()
    }

    /// `get_owner_key()`: the key of the object.
    fn owner_key(&self) -> i64 {
        self.state().obj.key
    }

    /// `get_table()`: the table of the object. Throws if the ref to it is null or stale.
    fn table(&self) -> &Table {
        self.state().obj.table() // Throws
    }

    /// The table of the object, even if it is detached.
    fn unchecked_table(&self) -> &Table {
        self.state().obj.unchecked_table()
    }

    /// `get_property_name()`: the name of the column, which stays there.
    fn property_name(&self) -> StringData {
        self.table().column_name(self.col_key()) // Throws
    }

    /// The index of the element with this number in its `StableIndex`, if it still exists. Only lists of mixed values
    /// and dictionaries have such numbers.
    fn find_salt(&self, salt: i64) -> Option<usize> {
        let index = StableIndex::element(salt).to_bits();
        let ndx = match (self.as_list_of_mixed(), self.as_dictionary()) {
            (Some(list), _) => list.find_index(index),             // Throws
            (_, Some(dictionary)) => dictionary.find_index(index), // Throws
            _ => return None,
        };
        (ndx != usize::MAX).then_some(ndx)
    }
}

/// `LstBase`: any list.
pub(crate) trait ListBase: CollectionBase {
    /// `insert_any(ndx, value)`
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the list.
    unsafe fn insert_any(&self, ndx: usize, value: Mixed);

    /// `set_any(ndx, value)`
    ///
    /// # Safety
    /// As for [`insert_any`](Self::insert_any).
    unsafe fn set_any(&self, ndx: usize, value: Mixed);

    /// `remove(from, to)`: removes the elements from `from` to before `to`.
    fn remove_range(&self, from: usize, to: usize);

    /// `move(from, to)`
    fn move_element(&self, from: usize, to: usize);

    /// `get_data_type()`
    fn data_type(&self) -> i32;
}

/// `SetBase`: any set.
pub(crate) trait SetBase: CollectionBase {
    /// `insert_any(value)`: the index, and whether the value is new.
    ///
    /// # Safety
    /// The data of a string or binary in `value` must be readable, and not in the set.
    unsafe fn insert_any(&self, value: Mixed) -> Pair;

    /// `erase_any(value)`: the index, and whether the value was there.
    ///
    /// # Safety
    /// As for [`insert_any`](Self::insert_any).
    unsafe fn erase_any(&self, value: Mixed) -> Pair;
}

/// `check_level()`, for a collection at this level that gets another in it.
pub(crate) fn check_level(level: u8) {
    const MAX_LEVEL: u8 = 100;
    if level >= MAX_LEVEL {
        throw(Class::LogicError, code::LimitExceeded, b"Max nesting level reached");
    }
}

/// What has a collection: an object, or another collection.
pub(crate) trait CollectionParent {
    /// `get_path()`
    fn path(&self) -> FullPath;

    /// `get_short_path()`
    fn short_path(&self) -> Path;

    /// `get_stable_path()`
    fn stable_path(&self) -> LocalVec<StableIndex>;

    /// `add_index(path, index)`: adds the element with this index to `path`.
    fn add_index(&self, path: &mut Path, index: u64);

    /// `get_col_key()`
    fn col_key(&self) -> i64;

    /// `get_table()`
    fn table(&self) -> TableRef;

    /// `get_object()`
    fn object(&self) -> &Obj;

    /// `update_if_needed()`
    fn update_if_needed(&self) -> UpdateStatus;

    /// `parent_version()`
    fn parent_version(&self) -> u32;

    /// `update_content_version()`
    fn update_content_version(&self);

    /// `get_collection_ref(index, type)`
    fn collection_ref(&self, index: u64, collection_type: CollectionType) -> usize;

    /// `check_collection_ref(index, type)`: whether the index has a collection of this type.
    fn has_collection(&self, index: u64, collection_type: CollectionType) -> bool;

    /// `set_collection_ref(index, ref, type)`
    fn set_collection_ref(&self, index: u64, r#ref: usize, collection_type: CollectionType);
}

/// Who has a collection.
enum Owner {
    None,
    /// The object in the state.
    Object,
    Shared(Arc<dyn CollectionParent>),
    /// One that outlives the collection.
    Borrowed(NonNull<dyn CollectionParent>),
}

/// `CollectionBaseImpl<Interface>`: the state of every accessor.
///
/// It must stay in place from when it has a tree, because the tree has a pointer to `as_parent`. The allocator is null or
/// alive.
pub(crate) struct CollectionBaseImpl {
    /// What the tree has as its parent.
    as_parent: ArrayParent,
    kind: CollectionType,
    nullable: bool,
    /// The object of the owner.
    obj: Obj,
    owner: Owner,
    index: u64,
    col_key: i64,
    content_version: Cell<u64>,
    last_content_version: Cell<u64>,
    parent_version: Cell<u32>,
    alloc: *mut u8,
}

static COLLECTION_AS_PARENT: ParentMethods = ParentMethods::new(child_ref, update_child_ref);

/// `get_child_ref(ndx)`
///
/// # Safety
/// `parent` must be the `as_parent` of a [`CollectionBaseImpl`].
unsafe extern "C-unwind" fn child_ref(parent: *const u8, _ndx: usize) -> usize {
    // SAFETY: same contract.
    let state = unsafe { &*parent.sub(offset_of!(CollectionBaseImpl, as_parent)).cast::<CollectionBaseImpl>() };
    state.collection_ref() // Throws
}

/// `update_child_ref(ndx, ref)`
///
/// # Safety
/// As for [`child_ref`].
unsafe extern "C-unwind" fn update_child_ref(parent: *mut u8, _ndx: usize, r#ref: usize) {
    // SAFETY: same contract.
    let state = unsafe { &*parent.sub(offset_of!(CollectionBaseImpl, as_parent)).cast::<CollectionBaseImpl>() };
    state.set_collection_ref(r#ref) // Throws
}

impl CollectionBaseImpl {
    /// `CollectionBaseImpl(col_key)`: a collection without an owner.
    pub(crate) fn new(kind: CollectionType, col_key: i64) -> Self {
        CollectionBaseImpl {
            as_parent: ArrayParent::new(&COLLECTION_AS_PARENT),
            kind,
            nullable: col_key & COL_NULLABLE != 0,
            obj: Obj::null(),
            owner: Owner::None,
            index: 0,
            col_key,
            content_version: Cell::new(0),
            last_content_version: Cell::new(0),
            parent_version: Cell::new(0),
            alloc: null_mut(),
        }
    }

    /// `CollectionBaseImpl()`: a collection without a column.
    pub(crate) fn empty(kind: CollectionType) -> Self {
        CollectionBaseImpl { nullable: false, ..Self::new(kind, L::ColKey_null_value) }
    }

    /// `CollectionBaseImpl(parent, index)`: the collection that is an element of `parent`.
    ///
    /// # Safety
    /// `parent` must outlive the collection. Its object must have a table.
    pub(crate) unsafe fn in_parent(
        kind: CollectionType,
        parent: &(dyn CollectionParent + 'static),
        index: u64,
    ) -> Self {
        let obj = parent.object().clone();
        // SAFETY: same contract.
        let alloc = unsafe { obj_get_alloc(&obj) }; // Throws
        CollectionBaseImpl {
            obj,
            index,
            nullable: false,
            owner: Owner::Borrowed(NonNull::from(parent)),
            alloc,
            ..Self::new(kind, parent.col_key())
        }
    }

    /// The copy constructor. The copy has the same owner, and is not up to date.
    pub(crate) fn copy(&self) -> Self {
        let owner = match &self.owner {
            Owner::Shared(parent) => Owner::Shared(parent.clone()),
            _ => Owner::Object,
        };
        CollectionBaseImpl {
            obj: self.obj.clone(),
            owner,
            index: self.index,
            nullable: self.nullable,
            alloc: self.alloc,
            ..Self::new(self.kind, self.col_key)
        }
    }

    /// `set_owner(obj, col_key)`: the collection of this column of the object.
    pub(crate) fn set_owner(&mut self, owner: &Obj, col_key: i64) {
        self.obj = owner.clone();
        self.owner = Owner::Object;
        // SAFETY: the object is one that has this column.
        self.index = unsafe { build_index(owner, col_key) }; // Throws
        if owner.truthy() {
            // SAFETY: the object has a table.
            self.alloc = unsafe { obj_get_alloc(owner) }; // Throws
        }
    }

    /// `m_alloc = alloc`, for a collection whose owner has no table.
    ///
    /// # Safety
    /// The allocator must outlive the collection.
    pub(crate) unsafe fn set_allocator(&mut self, alloc: *mut u8) {
        self.alloc = alloc;
    }

    /// `set_owner(parent, index)`: the collection that is an element of `parent`.
    pub(crate) fn set_owner_parent(&mut self, parent: Arc<dyn CollectionParent>, index: u64) {
        self.obj = parent.object().clone(); // Throws
        self.owner = Owner::Shared(parent);
        self.index = index;
        if self.obj.truthy() {
            // SAFETY: the object has a table.
            self.alloc = unsafe { obj_get_alloc(&self.obj) }; // Throws
        }
        // The next access must read the collection.
        self.content_version.set(0);
    }

    /// The `ArrayParent*` of this collection.
    pub(crate) fn array_parent(&self) -> *mut u8 {
        let this = core::ptr::from_ref(self).cast::<u8>();
        this.wrapping_add(offset_of!(CollectionBaseImpl, as_parent)).cast_mut()
    }

    pub(crate) fn is_nullable(&self) -> bool {
        self.nullable
    }

    pub(crate) fn col_key(&self) -> i64 {
        self.col_key
    }

    /// `&get_obj()`: the object of the owner. It has no table if there is no owner.
    pub(crate) fn obj(&self) -> &Obj {
        &self.obj
    }

    /// `get_obj().get_table()`
    pub(crate) fn obj_table(&self) -> TableRef {
        self.obj.table_ref()
    }

    /// `get_path()`: where the collection is, from its table.
    pub(crate) fn path(&self) -> FullPath {
        let parent = self.parent();
        let mut path = parent.path(); // Throws
        parent.add_index(&mut path.path_from_top, self.index); // Throws
        path
    }

    /// `get_short_path()`: where the collection is in its object.
    pub(crate) fn short_path(&self) -> Path {
        let parent = self.parent();
        let mut path = parent.short_path(); // Throws
        parent.add_index(&mut path, self.index); // Throws
        path
    }

    /// `get_stable_path()`: as [`short_path`](Self::short_path), with indices that do not change
    /// when elements move.
    pub(crate) fn stable_path(&self) -> LocalVec<StableIndex> {
        let mut path = self.parent().stable_path(); // Throws
        path.push(StableIndex::from_bits(self.index)); // Throws
        path
    }

    /// `is_attached()`: whether the owner has a place for the collection. This does not throw.
    pub(crate) fn is_attached(&self) -> bool {
        let Some(parent) = self.try_parent() else { return false };
        attempt(|| {
            let status = parent.update_if_needed(); // Throws
            if status == UpdateStatus::Updated {
                // The next access must read the collection.
                self.content_version.set(0);
            }
            status != UpdateStatus::Detached && parent.has_collection(self.index, self.kind)
        })
        .unwrap_or(false)
    }

    /// `has_changed()`: whether the content is another than at the last call. `update` is the
    /// `update_if_needed()` of the class. This does not throw.
    pub(crate) fn has_changed(&self, update: impl FnOnce()) -> bool {
        // If the update throws, the answer is no.
        attempt(update).is_ok() && {
            let version = self.content_version.get();
            self.last_content_version.replace(version) != version
        }
    }

    /// `parent_version()`
    pub(crate) fn parent_version(&self) -> u32 {
        self.parent_version.get()
    }

    /// `get_owner_key()`
    pub(crate) fn owner_key(&self) -> i64 {
        self.obj.key
    }

    fn try_parent(&self) -> Option<&dyn CollectionParent> {
        match &self.owner {
            Owner::None => None,
            Owner::Object => Some(&self.obj),
            Owner::Shared(parent) => Some(&**parent),
            // SAFETY: it outlives this.
            Owner::Borrowed(parent) => Some(unsafe { parent.as_ref() }),
        }
    }

    /// `check_parent()`, then `*m_parent`
    fn parent(&self) -> &dyn CollectionParent {
        self.try_parent()
            .unwrap_or_else(|| throw(Class::StaleAccessor, code::StaleAccessor, b"Collection has no owner"))
    }

    /// `get_alloc()`
    pub(crate) fn allocator(&self) -> *mut u8 {
        if self.alloc.is_null() {
            throw(Class::StaleAccessor, code::StaleAccessor, b"Allocator not set");
        }
        self.alloc
    }

    /// The counter of `Allocator::get_content_version()`.
    fn content_counter(&self) -> &AtomicU64 {
        // SAFETY: a collection with a parent has an allocator, which is alive.
        unsafe { &*self.allocator().add(L::Allocator_m_content_versioning_counter).cast() }
    }

    /// `get_update_status()`: whether the tree must be read again. The versions are then those of
    /// the parent.
    pub(crate) fn update_status(&self) -> UpdateStatus {
        let Some(parent) = self.try_parent() else { return UpdateStatus::Detached };
        let status = parent.update_if_needed(); // Throws
        if status == UpdateStatus::Detached {
            return status;
        }
        let content_version = self.content_counter().load(Ordering::Acquire);
        let parent_version = parent.parent_version();
        if self.content_version.get() == content_version && self.parent_version.get() == parent_version {
            return status;
        }
        self.content_version.set(content_version);
        self.parent_version.set(parent_version);
        UpdateStatus::Updated
    }

    /// `should_update()`. It throws if there is no owner any more.
    pub(crate) fn should_update(&self) -> bool {
        self.parent();
        match self.update_status() {
            UpdateStatus::Detached => {
                throw(Class::StaleAccessor, code::StaleAccessor, b"Parent no longer exists")
            }
            status => status == UpdateStatus::Updated,
        }
    }

    /// `update_content_version()`
    pub(crate) fn update_content_version(&self) {
        self.content_version.set(self.content_counter().load(Ordering::Acquire));
    }

    /// `bump_content_version()`
    pub(crate) fn bump_content_version(&self) {
        self.content_version.set(self.content_counter().fetch_add(1, Ordering::AcqRel) + 1);
        self.parent().update_content_version();
    }

    /// `get_table_unchecked()`: the table of the owner.
    pub(crate) fn table(&self) -> &Table {
        let table = self.parent().table(); // Throws
        // SAFETY: the table of the parent is alive as long as the collection is used.
        unsafe { Table::from_ptr(table.table) }
    }

    /// `get_obj().get_target_table(col_key)`: the table that a column of links points to.
    pub(crate) fn target_table(&self) -> TableRef {
        // SAFETY: the object is valid.
        unsafe { get_target_table(&self.obj, self.col_key) } // Throws
    }

    /// `set_backlink(col_key, link)`: from the target of the link to the owner.
    pub(crate) fn set_backlink(&self, link: ObjLink) {
        self.parent().object().set_backlink(self.col_key, link) // Throws
    }

    /// `replace_backlink(col_key, old_link, new_link, state)`. If this is true, the objects in
    /// `state` must be removed.
    pub(crate) fn replace_backlink(&self, old_link: ObjLink, new_link: ObjLink, state: &mut CascadeState) -> bool {
        self.parent().object().replace_backlink(self.col_key, old_link, new_link, state) // Throws
    }

    /// `remove_backlink(col_key, link, state)`. The result is that of
    /// [`replace_backlink`](Self::replace_backlink).
    pub(crate) fn remove_backlink(&self, link: ObjLink, state: &mut CascadeState) -> bool {
        self.parent().object().remove_backlink(self.col_key, link, state) // Throws
    }

    /// `*get_table()`: the table of the owner. Throws if its accessor is for another table now.
    pub(crate) fn checked_table(&self) -> &Table {
        let table = self.parent().table(); // Throws
        // SAFETY: the table of the parent is alive as long as the collection is used.
        unsafe { Table::from_ref(&table) } // Throws
    }

    /// `get_replication()`
    pub(crate) fn replication(&self) -> Option<&Replication> {
        self.checked_table().repl() // Throws
    }

    /// `get_collection_ref()`
    pub(crate) fn collection_ref(&self) -> usize {
        self.parent().collection_ref(self.index, self.kind) // Throws
    }

    /// `update_child_ref(ndx, ref)`: stores the ref of the collection in its owner.
    pub(crate) fn set_collection_ref(&self, r#ref: usize) {
        self.parent().set_collection_ref(self.index, r#ref, self.kind) // Throws
    }

    /// `new BPlusTree<T>(get_alloc())` with this collection as its parent, for the collection to
    /// own.
    fn new_tree<E: Bpt>(&self) -> *mut u8 {
        let alloc = self.allocator(); // Throws
        // SAFETY: the allocator is that of the table.
        let tree = ManuallyDrop::new(unsafe { TreeCell::<E>::detached(alloc) }).as_ptr(); // Throws
        // SAFETY: this is a tree. The collection is its parent.
        unsafe { TreeRef::from_ptr(tree).set_parent(self.array_parent(), 0) };
        tree
    }
}

/// A `std::unique_ptr` to a B+-tree of these elements.
pub(crate) struct TreeCell<E>(Cell<*mut u8>, PhantomData<E>);

impl<E: Bpt> TreeCell<E> {
    pub(crate) const fn new() -> Self {
        TreeCell(Cell::new(null_mut()), PhantomData)
    }

    /// `new BPlusTree<T>(alloc)`
    ///
    /// # Safety
    /// `alloc` must be a valid allocator for as long as this has the tree.
    pub(crate) unsafe fn detached(alloc: *const u8) -> Self {
        struct Block(*mut u8, usize);
        impl Drop for Block {
            fn drop(&mut self) {
                // SAFETY: the block is from `operator new`, and has this size.
                unsafe { operator_delete(self.0, self.1) }
            }
        }
        // SAFETY: the block has the size of the tree, which stays there. Same contract for the allocator.
        unsafe {
            let block = Block(operator_new(E::TREE_SIZE), E::TREE_SIZE); // Throws
            construct_tree::<E>(block.0, alloc);
            TreeCell(Cell::new(ManuallyDrop::new(block).0), PhantomData)
        }
    }

    /// A tree that is attached to the nodes at `ref`.
    ///
    /// # Safety
    /// As for [`detached`](Self::detached). `ref` must be that of a tree of this class in the allocator.
    pub(crate) unsafe fn of_ref(alloc: *const u8, r#ref: usize) -> Self {
        // SAFETY: same contract.
        unsafe {
            let tree = Self::detached(alloc); // Throws
            bptree_init_from_ref(tree.tree_ref(), r#ref);
            tree
        }
    }

    /// The tree, if there is one.
    pub(crate) fn try_get(&self) -> Option<Tree<'_, E>> {
        let tree = self.0.get();
        // SAFETY: if the tree is not null, it is one of this type.
        (!tree.is_null()).then(|| unsafe { Tree::from_ptr(tree) })
    }

    pub(crate) fn get(&self) -> Tree<'_, E> {
        self.try_get().expect("the collection has a tree")
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.get()
    }

    /// Whether there is a tree, and it is attached.
    pub(crate) fn is_attached(&self) -> bool {
        self.try_get().is_some_and(Tree::is_attached)
    }

    pub(crate) fn tree_ref(&self) -> TreeRef<'_> {
        // SAFETY: this is a tree.
        unsafe { TreeRef::from_ptr(self.get().as_ptr()) }
    }

    /// Deletes the tree.
    pub(crate) fn reset(&self) {
        let old = self.0.replace(null_mut());
        if !old.is_null() {
            // SAFETY: this owned the tree, and does not have it any more.
            unsafe { TreeRef::from_ptr(old).delete() }
        }
    }

    /// Makes a tree if there is none, with the collection as its parent.
    pub(crate) fn ensure(&self, state: &CollectionBaseImpl) {
        if self.0.get().is_null() {
            self.0.set(state.new_tree::<E>()); // Throws
        }
    }
}

impl<E> Drop for TreeCell<E> {
    fn drop(&mut self) {
        let tree = self.0.get();
        if !tree.is_null() {
            // SAFETY: this owns the tree, which is not used again.
            unsafe { TreeRef::from_ptr(tree).delete() }
        }
    }
}
