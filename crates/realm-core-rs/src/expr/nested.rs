//! `Collection::get_any(QueryCtrlBlock&, Mixed, size_t)`: the values at a path into nested collections and links.

use super::path::Elem;
use crate::abi::array::LocalArray;
use crate::bplustree::{base_init_from_ref, TreeRef};
use crate::bpt::{with_tree, Tree};
use crate::collection_parent::elem::{MixE, StrE};
use crate::group::Group;
use crate::obj::mixed_string;
use crate::table::Table;
use crate::types::{data_type as dt, Mixed, ObjLink, StringData};

const COLLECTION_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/collection.cpp");

/// `Collection::QueryCtrlBlock`
#[derive(Clone, Default)]
pub(crate) struct PathSearch {
    pub(crate) path: Vec<Elem>,
    /// The values for each time that the end of the path is reached.
    pub(crate) matches: Vec<Vec<Mixed>>,
    pub(crate) path_only_unary_keys: bool,
    pub(crate) alloc: *const u8,
    pub(crate) group: *const Group,
}

impl PathSearch {
    /// `path_only_unary_keys` starts false: the values are those of a list.
    pub(crate) fn new() -> Self {
        PathSearch { path_only_unary_keys: false, alloc: core::ptr::null(), group: core::ptr::null(), ..Default::default() }
    }

    /// `Collection::get_any(ctrl, value, index)`: adds the values in `value` for the path from `index`.
    ///
    /// # Safety
    /// The allocator and the group must be valid, and `value` must be from the group.
    pub(crate) unsafe fn get_any(&mut self, value: Mixed, index: usize) {
        // SAFETY: same contract.
        unsafe { self.visit(value, index) } // Throws
    }

    fn push(&mut self, value: Mixed) {
        self.matches.last_mut().expect("the end of the path adds a vector").push(value);
    }

    /// # Safety
    /// As for [`get_any`](Self::get_any).
    unsafe fn found(&mut self, value: Mixed, index: usize) {
        if index + 1 == self.path.len() {
            self.push(value);
        } else {
            // SAFETY: same contract.
            unsafe { self.visit(value, index + 1) } // Throws
        }
    }

    /// # Safety
    /// As for [`get_any`](Self::get_any).
    unsafe fn visit(&mut self, value: Mixed, index: usize) {
        if index + 1 == self.path.len() {
            self.matches.push(Vec::new());
        }
        let element = self.path[index].clone();
        // SAFETY: same contract. The type says what the value has.
        unsafe {
            match (value.data_type(), &element) {
                (dt::DICTIONARY, Elem::Key(_) | Elem::All) => self.visit_dictionary(value.int_val() as usize, index),
                (dt::LIST, Elem::All | Elem::Index(_)) => self.visit_list(value.int_val() as usize, index),
                (dt::TYPED_LINK, Elem::Key(name)) => self.visit_object(value.link(), name, index),
                _ => {}
            }
        } // Throws
    }

    /// # Safety
    /// As for [`get_any`](Self::get_any), and the ref must be 0 or that of a dictionary.
    unsafe fn visit_dictionary(&mut self, r#ref: usize, index: usize) {
        if r#ref == 0 {
            return;
        }
        let alloc = self.alloc;
        let element = self.path[index].clone();
        // SAFETY: same contract. The dictionary has a tree with the keys and one with the values.
        unsafe {
            let top = LocalArray::new(alloc);
            top.as_ptr().init_from_ref(r#ref);
            let attach = |tree: TreeRef<'_>, ndx| {
                tree.set_parent(top.as_array_parent(), ndx);
                tree.init_from_parent(); // Throws
            };
            let search = |keys: Tree<'_, StrE>| {
                if keys.len() == 0 {
                    return;
                }
                let range = match &element {
                    Elem::Key(key) => {
                        let found = keys.find_first(StringData { data: key.as_ptr(), size: key.len() }); // Throws
                        let Some(ndx) = found else {
                            return self.key_not_found(key, keys, index); // Throws
                        };
                        ndx..ndx + 1
                    }
                    _ => 0..keys.len(),
                };
                let visit = |values: Tree<'_, MixE>| {
                    for ndx in range {
                        self.found(values.get(ndx), index); // Throws
                    }
                };
                with_tree(alloc, |tree| attach(tree, 1), visit) // Throws
            };
            with_tree(alloc, |tree| attach(tree, 0), search) // Throws
        }
    }

    /// The dictionary does not have `key`, which can also ask for all of its keys.
    fn key_not_found(&mut self, key: &[u8], keys: Tree<'_, StrE>, index: usize) {
        let end_of_path = index + 1 == self.path.len();
        if key == b"@keys" {
            self.path_only_unary_keys = false;
            if !end_of_path {
                crate::terminate::terminate(c"Assertion failed: end_of_path", COLLECTION_CPP, 166)
            }
            // SAFETY: the function uses only its argument.
            unsafe {
                keys.for_all(|key| {
                    self.push(mixed_string(key));
                    true
                })
            }
        } else if end_of_path {
            self.push(Mixed::NULL);
        }
    }

    /// # Safety
    /// As for [`get_any`](Self::get_any), and the ref must be 0 or that of a list.
    unsafe fn visit_list(&mut self, r#ref: usize, index: usize) {
        if r#ref == 0 {
            return;
        }
        let element = self.path[index].clone();
        let alloc = self.alloc;
        let visit = |list: Tree<'_, MixE>| {
            let len = list.len();
            let range = match element {
                Elem::Index(usize::MAX) => len.saturating_sub(1)..len,
                Elem::Index(ndx) if ndx < len => ndx..ndx + 1,
                Elem::Index(_) => 0..0,
                _ => 0..len,
            };
            for ndx in range {
                // SAFETY: same contract. The value is from the group.
                unsafe { self.found(list.get(ndx), index) } // Throws
            }
        };
        // SAFETY: same contract.
        unsafe { with_tree(alloc, |tree| base_init_from_ref(tree, r#ref), visit) } // Throws
    }

    /// # Safety
    /// As for [`get_any`](Self::get_any).
    unsafe fn visit_object(&mut self, link: ObjLink, name: &[u8], index: usize) {
        // SAFETY: same contract.
        let obj = unsafe { (*self.group).object(link) }; // Throws
        let table_ref = obj.table_ref();
        // SAFETY: the table lives as long as the group.
        let table = unsafe { Table::from_ref(&table_ref) }; // Throws
        let col = table.column_key(StringData { data: name.as_ptr(), size: name.len() });
        if col == super::COLKEY_NULL {
            return;
        }
        let mut value = obj.value(col); // Throws
        if value.is_type(dt::LINK) && index + 1 != self.path.len() {
            let target = obj.target_table(col); // Throws
            // SAFETY: as above.
            let table = unsafe { Table::from_ref(&target) }.key(); // Throws
            value = Mixed::from_link(ObjLink { table, key: value.int_val(), _pad: 0 });
        }
        // SAFETY: same contract. The value is from the group.
        unsafe { self.found(value, index) } // Throws
    }
}
