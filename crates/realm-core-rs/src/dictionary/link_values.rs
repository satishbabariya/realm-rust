//! `DictionaryLinkValues`: a dictionary of links as a list of objects, for a query or a view.

use super::Dictionary;
use crate::obj::Obj;
use crate::obj_list::ObjList;
use crate::table::{TableVersion, TableVersions};
use crate::types::data_type;

const NULL_KEY: i64 = -1;

pub(crate) struct DictionaryLinkValues {
    source: Dictionary,
}

impl DictionaryLinkValues {
    /// `DictionaryLinkValues(source)`
    pub(super) fn new(source: &Dictionary) -> Self {
        DictionaryLinkValues { source: source.copy() }
    }
}

impl ObjList for DictionaryLinkValues {
    fn len(&self) -> usize {
        self.source.len()
    }

    /// Null if the value is not a link.
    fn key(&self, ndx: usize) -> i64 {
        let value = self.source.get_any(ndx); // Throws
        if value.is_type(data_type::LINK) || value.is_type(data_type::TYPED_LINK) {
            value.int_val()
        } else {
            NULL_KEY
        }
    }

    fn object(&self, ndx: usize) -> Obj {
        self.source.linked_object(&self.source.get_any(ndx)) // Throws
    }

    fn sync_if_needed(&self) {
        self.source.update_if_needed(); // Throws
    }

    fn add_dependencies(&self, versions: &mut TableVersions) {
        let owner = self.source.base().obj();
        if owner.is_valid() {
            let table = owner.table(); // Throws
            versions.push(TableVersion { table: table.key(), content_version: table.content_version() }); // Throws
        }
    }

    fn clone_list(&self) -> Box<dyn ObjList> {
        Box::new(Self::new(&self.source))
    }

    fn owning_obj(&self) -> Obj {
        self.source.base().obj().clone()
    }

    fn owning_col_key(&self) -> i64 {
        self.source.base().col_key()
    }
}
