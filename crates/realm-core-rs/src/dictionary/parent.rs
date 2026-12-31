//! A dictionary as a collection, and as the parent of those in it. The index of a nested collection is
//! the key that its element has in the tree of values.

use super::{string_bytes, throw_stale, Dictionary};
use crate::collection::base::{
    Aggregate, CollectionBase, CollectionBaseImpl, CollectionParent, CollectionPtr, CollectionType, UpdateStatus,
};
use crate::error::Error;
use crate::error::noexcept;
use crate::obj::Obj;
use crate::obj_list::ObjList;
use crate::path_element::{FullPath, Path, PathElement};
use crate::to_string::OStream;
use crate::transact_log::StableIndex;
use crate::dictionary::json::LinkPrinter;
use crate::types::{data_type, Mixed, NodeRef, TableRef};

impl CollectionBase for Dictionary {
    fn state(&self) -> &CollectionBaseImpl {
        self.base()
    }
    fn len(&self) -> usize {
        self.len()
    }
    fn get_any(&self, ndx: usize) -> Result<Mixed<'_>, Error> {
        self.get_any(ndx)
    }
    fn find_any(&self, value: Mixed) -> usize {
        self.find_first(value).unwrap_or(usize::MAX) // Throws
    }
    fn aggregate(&self, kind: Aggregate) -> Option<Mixed<'_>> {
        self.aggregate(kind) // Throws
    }
    fn clear(&self) {
        self.clear()
    }
    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }
    fn to_json(&self, out: &mut OStream, mode: i32, print_link: LinkPrinter<'_>) {
        self.to_json(out, mode, print_link)
    }
    fn insert_collection(&self, element: &PathElement, collection_type: CollectionType) -> Result<(), Error> {
        self.insert_collection(element, collection_type)
    }
    fn dictionary_at(&self, element: &PathElement) -> CollectionPtr {
        self.dictionary_at(element)
    }
    fn list_at(&self, element: &PathElement) -> CollectionPtr {
        self.list_at(element)
    }
    fn with_path_element(&self, ndx: usize, f: &mut dyn FnMut(&PathElement)) {
        let key = self.get_key(ndx); // Throws
        PathElement::with_copied_key(string_bytes(&key), f) // Throws
    }
    fn clone_as_obj_list(&self) -> Option<Box<dyn ObjList>> {
        (self.value_type() == data_type::LINK).then(|| self.as_obj_list()) // Throws
    }
    fn as_dictionary(&self) -> Option<&Dictionary> {
        Some(self)
    }
}

impl CollectionParent for Dictionary {
    fn path(&self) -> FullPath {
        self.base().path() // Throws
    }

    fn short_path(&self) -> Path {
        self.base().short_path() // Throws
    }

    fn stable_path(&self) -> Vec<StableIndex> {
        self.base().stable_path() // Throws
    }

    fn col_key(&self) -> i64 {
        self.base().col_key()
    }

    fn table(&self) -> TableRef {
        self.base().obj_table()
    }

    fn object(&self) -> &Obj {
        self.base().obj()
    }

    fn update_if_needed(&self) -> UpdateStatus {
        self.update_if_needed()
    }

    fn parent_version(&self) -> u32 {
        self.base().parent_version()
    }

    fn update_content_version(&self) {
        self.base().update_content_version()
    }

    /// `get_collection_ref(index, type)`
    fn collection_ref(&self, index: u64, collection_type: CollectionType) -> Option<NodeRef> {
        let Some(ndx) = self.find_key_of(index) else { throw_stale(b"This collection is no more") };
        let value = self.values().get(ndx); // Throws
        if !value.is_type(collection_type.data_type()) {
            collection_type.throw_not_this();
        }
        value.root()
    }

    /// `check_collection_ref(index, type)`
    fn has_collection(&self, index: u64, collection_type: CollectionType) -> bool {
        noexcept(|| {
            self.find_key_of(index).is_some_and(|ndx| self.values().get(ndx).is_type(collection_type.data_type()))
        })
    }

    /// `set_collection_ref(index, ref, type)`
    fn set_collection_ref(&self, index: u64, root: Option<NodeRef>, collection_type: CollectionType) {
        let Some(ndx) = self.find_key_of(index) else { throw_stale(b"Collection has been deleted") };
        self.values().set(ndx, collection_type.mixed(root)) // Throws
    }

    /// `add_index(path, index)`
    fn add_index(&self, path: &mut Path, index: u64) {
        let key = self.key(self.find_key_of(index).unwrap_or(usize::MAX)); // Throws
        path.push_key(string_bytes(&key)); // Throws
    }
}
