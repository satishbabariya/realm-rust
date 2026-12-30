//! `Collection::get_any(QueryCtrlBlock&, Mixed, size_t)`: the values at a path into nested collections and links.

use crate::alloc::AllocRef;
use super::path::Elem;
use crate::array::LocalArray;
use crate::btree::BTree;
use crate::collection_parent::elem::{MixE, StrE};
use crate::table::Table;
use crate::obj::mixed_string;
use crate::types::{data_type as dt, Mixed, NodeRef, ObjLink, TableRef};

const COLLECTION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/collection.cpp");

/// `Collection::QueryCtrlBlock`
#[derive(Clone)]
pub(crate) struct PathSearch {
    pub(crate) path: Vec<Elem>,
    /// The values for each time that the end of the path is reached.
    /// Their data is in the file, which does not change meanwhile.
    pub(crate) matches: Vec<Vec<Mixed<'static>>>,
    pub(crate) path_only_unary_keys: bool,
    /// A table of the group that has the values.
    pub(crate) table: Option<TableRef>,
}

impl PathSearch {
    /// `path_only_unary_keys` starts false: the values are those of a list.
    pub(crate) fn new() -> Self {
        PathSearch {
            path: Vec::new(),
            matches: Vec::new(),
            path_only_unary_keys: false,
            table: None,
        }
    }

    /// `Collection::get_any(ctrl, value, index)`: adds the values in `value` for the path from `index`.
    ///
    /// # Safety
    /// `value` must be from the group of the table, and its data must be readable as long as this has the matches.
    pub(crate) unsafe fn get_any(&mut self, value: Mixed, index: usize) {
        self.visit(value, index) // Throws
    }

    fn table(&self) -> &Table {
        self.table.as_ref().expect("a search has a table").accessor()
    }

    fn allocator(&self) -> AllocRef {
        self.table().allocator()
    }

    fn push(&mut self, value: Mixed) {
        // SAFETY: the data is in the file, as said for the matches.
        let value = unsafe { value.outliving() };
        self.matches.last_mut().expect("the end of the path adds a vector").push(value);
    }

    fn found(&mut self, value: Mixed, index: usize) {
        if index + 1 == self.path.len() {
            self.push(value);
        } else {
            self.visit(value, index + 1) // Throws
        }
    }

    fn visit(&mut self, value: Mixed, index: usize) {
        if index + 1 == self.path.len() {
            self.matches.push(Vec::new());
        }
        let element = self.path[index].clone();
        match (value.data_type(), &element) {
            (dt::DICTIONARY, Elem::Key(_) | Elem::All) => {
                value.root().into_iter().for_each(|root| self.visit_dictionary(root, index)); // Throws
            }
            (dt::LIST, Elem::All | Elem::Index(_)) => {
                value.root().into_iter().for_each(|root| self.visit_list(root, index)); // Throws
            }
            (dt::TYPED_LINK, Elem::Key(name)) => self.visit_object(value.link(), name, index), // Throws
            _ => {}
        }
    }

    fn visit_dictionary(&mut self, root: NodeRef, index: usize) {
        let alloc = self.allocator();
        let element = self.path[index].clone();
        // The dictionary has a tree with the keys and one with the values.
        let top = LocalArray::new(alloc);
        top.init_from_ref(root);
        let keys = BTree::<StrE>::at(alloc, top.child_at(0));
        if keys.len() == 0 {
            return;
        }
        let range = match &element {
            Elem::Key(key) => {
                let found = keys.find(Some(key)); // Throws
                let Some(ndx) = found else {
                    return self.key_not_found(key, &keys, index); // Throws
                };
                ndx..ndx + 1
            }
            _ => 0..keys.len(),
        };
        let values = BTree::<MixE>::at(alloc, top.child_at(1));
        for ndx in range {
            self.found(values.get(ndx), index); // Throws
        }
    }

    /// The dictionary does not have `key`, which can also ask for all of its keys.
    fn key_not_found(&mut self, key: &[u8], keys: &BTree<StrE>, index: usize) {
        let end_of_path = index + 1 == self.path.len();
        if key == b"@keys" {
            self.path_only_unary_keys = false;
            if !end_of_path {
                crate::terminate::terminate(c"Assertion failed: end_of_path", COLLECTION_CPP, 166)
            }
            keys.for_each(|key, _| self.push(mixed_string(key)));
        } else if end_of_path {
            self.push(Mixed::NULL);
        }
    }

    fn visit_list(&mut self, root: NodeRef, index: usize) {
        let element = self.path[index].clone();
        let list = BTree::<MixE>::at(self.allocator(), root);
        let len = list.len();
        let range = match element {
            Elem::Index(usize::MAX) => len.saturating_sub(1)..len,
            Elem::Index(ndx) if ndx < len => ndx..ndx + 1,
            Elem::Index(_) => 0..0,
            _ => 0..len,
        };
        for ndx in range {
            self.found(list.get(ndx), index) // Throws
        }
    }

    fn visit_object(&mut self, link: ObjLink, name: &[u8], index: usize) {
        let obj = self.table().group().object(link); // Throws
        let table_ref = obj.table_ref();
        let table = table_ref.table(); // Throws
        let col = table.column_key(name);
        if col == super::COLKEY_NULL {
            return;
        }
        let mut value = obj.value(col); // Throws
        if value.is_type(dt::LINK) && index + 1 != self.path.len() {
            let target = obj.target_table(col); // Throws
            let table = target.table().key(); // Throws
            value = Mixed::from_link(ObjLink { table, key: value.int_val(), _pad: 0 });
        }
        self.found(value, index) // Throws
    }
}
