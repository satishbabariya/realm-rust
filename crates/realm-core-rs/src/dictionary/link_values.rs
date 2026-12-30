//! `DictionaryLinkValues`: a dictionary of links as a list of objects, for a query or a view.

use core::mem::offset_of;

use super::Dictionary;
use crate::libstdcxx::StdVec;
use crate::obj::Obj;
use crate::obj_list::{ObjListClass, ObjListPart};
use crate::types::{data_type, TableRef};

const NULL_KEY: i64 = -1;

pub(crate) struct DictionaryLinkValues {
    as_obj_list: ObjListPart<DictionaryLinkValues>,
    source: Dictionary,
}

impl DictionaryLinkValues {
    /// `DictionaryLinkValues(source)`
    pub(super) fn new(source: &Dictionary) -> Self {
        DictionaryLinkValues { as_obj_list: ObjListPart::new(), source: source.copy() }
    }
}

// SAFETY: this is the offset of that part.
unsafe impl ObjListClass for DictionaryLinkValues {
    const OBJ_LIST: usize = offset_of!(DictionaryLinkValues, as_obj_list);

    fn len(&self) -> usize {
        self.source.len()
    }

    fn target_table(&self) -> TableRef {
        self.source.base().target_table() // Throws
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

    fn add_dependencies(&self, versions: &mut StdVec<[u64; 2]>) {
        let owner = self.source.base().obj();
        if owner.is_valid() {
            let table = owner.table(); // Throws
            versions.push([table.key().into(), table.content_version()]); // Throws
        }
    }

    fn clone_list(&self) -> Self {
        Self::new(&self.source)
    }

    fn owning_obj(&self) -> Obj {
        self.source.base().obj().clone()
    }

    fn owning_col_key(&self) -> i64 {
        self.source.base().col_key()
    }
}
