//! The conditions about the targets of links: `LinksToNode`.

use core::ops::Range;

use super::column::{Links, Reader, Refs};
use super::{Base, Condition, Description, Node, Op};
use crate::abi::array::stack_array;
use crate::bpt::{with_tree, Bpt, Tree};
use crate::bplustree::{base_init_from_ref, TreeRef};
use crate::cluster::Cluster;
use crate::collection_parent::elem::MixE;
use crate::lst::key::KeyE;
use crate::col_key::{col_attrs, ATTR_COLLECTION, ATTR_DICTIONARY};
use crate::mixed::compare;
use crate::table::columns::{get_opposite_table, get_opposite_table_key};
use crate::table::Table;
use crate::types::{Mixed, ObjLink};

const NULL_KEY: i64 = -1;

enum Leaf {
    /// One link in each object.
    Links(Reader<Links>),
    /// Lists, sets or dictionaries.
    Collections(Reader<Refs>),
}

impl Leaf {
    fn new(column: i64) -> Self {
        match col_attrs(column) & ATTR_COLLECTION {
            0 => Leaf::Links(Reader::default()),
            _ => Leaf::Collections(Reader::default()),
        }
    }
}

struct LinksTo {
    /// Whether this looks for links to one of the objects, or for one that is not to the first of them.
    is_equal: bool,
    keys: Vec<i64>,
    leaf: Leaf,
}

/// `op` is `Equal` or `NotEqual`, which needs a key.
pub(crate) fn links_to(op: Op, keys: Vec<i64>, column: i64) -> Node {
    assert!(op == Op::Equal || !keys.is_empty());
    Node::new(column, 50.0, LinksTo { is_equal: op == Op::Equal, keys, leaf: Leaf::new(column) })
}

/// The first of the rows with a collection for which `is_match` is true.
///
/// # Safety
/// The refs must be those of trees of this class in the allocator of the cluster.
unsafe fn find_tree<E: Bpt>(
    refs: &Reader<Refs>,
    cluster: &Cluster,
    rows: Range<usize>,
    is_match: impl Fn(Tree<'_, E>) -> bool,
) -> Option<usize> {
    let find = |tree: Tree<'_, E>| {
        refs.find(rows, |r#ref| {
            if r#ref == 0 {
                return false;
            }
            // SAFETY: same contract.
            unsafe { base_init_from_ref(TreeRef::from_ptr(tree.as_ptr()), r#ref) }; // Throws
            is_match(tree)
        })
    };
    // SAFETY: same contract. The tree is only used after it is attached.
    unsafe { with_tree(cluster.table().allocator(), |_| (), find) } // Throws
}

/// The first of the rows with a dictionary for whose values `is_match` is true.
///
/// # Safety
/// The refs must be those of dictionaries in the allocator of the cluster.
unsafe fn find_dictionary(
    refs: &Reader<Refs>,
    cluster: &Cluster,
    rows: Range<usize>,
    is_match: impl Fn(Tree<'_, MixE>) -> bool,
) -> Option<usize> {
    let alloc = cluster.table().allocator();
    // SAFETY: the allocator of a table is valid.
    let mut top = unsafe { stack_array(alloc) };
    let top = top.ptr();
    refs.find(rows, |r#ref| {
        if r#ref == 0 {
            return false;
        }
        // SAFETY: same contract. The second element of a dictionary is the tree of its values.
        unsafe {
            top.init_from_ref(r#ref);
            let attach = |values: TreeRef<'_>| {
                values.set_parent(top.as_array_parent(), 1);
                values.init_from_parent(); // Throws
            };
            with_tree(alloc, attach, &is_match) // Throws
        }
    })
}

impl LinksTo {
    fn matches_links(&self, links: Tree<'_, KeyE>) -> bool {
        if self.is_equal {
            // A list or set of links has no null.
            // SAFETY: a key has no data elsewhere.
            self.keys.iter().any(|&key| key != NULL_KEY && unsafe { links.find_first(key) }.is_some())
        } else {
            (0..links.len()).any(|ndx| links.get(ndx) != self.keys[0])
        }
    }

    fn matches_values(&self, values: Tree<'_, MixE>, table: u32) -> bool {
        let link = |key| if key == NULL_KEY { Mixed::NULL } else { Mixed::from_link(ObjLink { key, table, _pad: 0 }) };
        if self.is_equal {
            // SAFETY: a link has no data elsewhere.
            return self.keys.iter().any(|&key| unsafe { values.find_first(link(key)) }.is_some()); // Throws
        }
        let link = link(self.keys[0]);
        let mut has_other = false;
        // SAFETY: the tree does not change here.
        unsafe {
            values.for_all(|value| {
                has_other = compare(&value, &link) != 0;
                !has_other
            });
        }
        has_other
    }
}

impl Condition for LinksTo {
    fn clone_box(&self) -> Box<dyn Condition> {
        let leaf = match self.leaf {
            Leaf::Links(_) => Leaf::Links(Reader::default()),
            Leaf::Collections(_) => Leaf::Collections(Reader::default()),
        };
        Box::new(LinksTo { is_equal: self.is_equal, keys: self.keys.clone(), leaf })
    }

    unsafe fn set_cluster(&mut self, base: &Base, cluster: &Cluster) {
        // SAFETY: same contract. The column is one of links, or of collections, whose leaves have refs.
        unsafe {
            match &mut self.leaf {
                Leaf::Links(leaf) => leaf.attach(cluster, base.column), // Throws
                Leaf::Collections(leaf) => leaf.attach(cluster, base.column), // Throws
            }
        }
    }

    fn find_first(&mut self, base: &Base, cluster: &Cluster, rows: Range<usize>) -> Option<usize> {
        match &self.leaf {
            Leaf::Links(links) if self.is_equal => {
                // As in C++, the first key that is found counts, not the first row.
                self.keys.iter().find_map(|&key| links.find_key(rows.clone(), key))
            }
            Leaf::Links(links) => links.find(rows, |key| key != self.keys[0]),
            Leaf::Collections(refs) if col_attrs(base.column) & ATTR_DICTIONARY != 0 => {
                let table = get_opposite_table_key(base.table(), base.column); // Throws
                // SAFETY: this is a column of dictionaries.
                unsafe { find_dictionary(refs, cluster, rows, |values| self.matches_values(values, table)) } // Throws
            }
            Leaf::Collections(_) if self.is_equal && self.keys == [NULL_KEY] => None,
            // SAFETY: this is a column of lists or sets of links.
            Leaf::Collections(refs) => unsafe { find_tree(refs, cluster, rows, |links| self.matches_links(links)) }, // Throws
        }
    }

    fn describe(&self, base: &Base, out: &mut Description) {
        let target = get_opposite_table(base.table(), base.column); // Throws
        // SAFETY: the group has the table.
        let table = unsafe { Table::from_ref(&target) }.key(); // Throws
        out.condition(base, if self.is_equal { Op::Equal } else { Op::NotEqual }, |out| {
            let has_list = self.keys.len() > 1;
            out.write(if has_list { b"{" } else { b"" });
            for (ndx, &key) in self.keys.iter().enumerate() {
                out.write(if ndx > 0 { b"," } else { b"" });
                out.link(key, table); // Throws
            }
            out.write(if has_list { b"}" } else { b"" });
        }); // Throws
    }

    fn class_name(&self) -> (&'static str, &'static str) {
        ("11LinksToNodeINS_", if self.is_equal { Op::Equal } else { Op::NotEqual }.class_name())
    }
}
