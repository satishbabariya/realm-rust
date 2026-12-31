//! `realm::PathElement`: a step in a path to a nested collection.

#![forbid(unsafe_code)]

use crate::printable::Print;
use crate::to_string::OStream;

/// One step: a column, a dictionary key, a list index, or every element (`*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PathElement {
    Column(i64),
    Key(Vec<u8>),
    Index(usize),
    All,
}

impl PathElement {
    /// `PathElement()`: every element.
    pub(crate) const ALL: Self = PathElement::All;

    /// `PathElement(size_t ndx)`
    pub(crate) const fn index(index: usize) -> Self {
        PathElement::Index(index)
    }

    /// Calls `f` with a key element.
    pub(crate) fn with_key<R>(key: &[u8], f: impl FnOnce(&PathElement) -> R) -> R {
        f(&PathElement::Key(key.to_vec())) // Throws
    }

    /// As [`with_key`](Self::with_key). C++ copies the element twice on the way, which only changed the order of
    /// heap allocations.
    pub(crate) fn with_copied_key<R>(key: &[u8], f: impl FnOnce(&PathElement) -> R) -> R {
        Self::with_key(key, f) // Throws
    }

    /// `get_col_key()`, if this is a column.
    pub(crate) fn as_column(&self) -> Option<i64> {
        match self {
            PathElement::Column(col_key) => Some(*col_key),
            _ => None,
        }
    }

    /// `get_key()`, for an element that is a key.
    pub(crate) fn get_key(&self) -> &[u8] {
        self.as_key().expect("the path element is a key")
    }

    /// `get_ndx()`, for an element that is an index.
    pub(crate) fn get_index(&self) -> usize {
        match self {
            PathElement::Index(index) => *index,
            _ => panic!("the path element is an index"),
        }
    }

    /// The key, if this is one.
    pub(crate) fn as_key(&self) -> Option<&[u8]> {
        match self {
            PathElement::Key(key) => Some(key),
            _ => None,
        }
    }

    /// `out << *this`
    fn write_to(&self, out: &mut OStream) {
        // Throws
        match self {
            PathElement::Column(col_key) => out.write(b"ColKey(").long(*col_key).write(b")"),
            PathElement::Key(key) => out.write(b"'").write(key).write(b"'"),
            PathElement::Index(0) => out.write(b"FIRST"),
            PathElement::Index(usize::MAX) => out.write(b"LAST"),
            PathElement::Index(index) => out.ulong(*index as u64),
            PathElement::All => out.put(b'*'),
        };
    }
}

/// `Path`: a `std::vector<PathElement>`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Path(Vec<PathElement>);

impl Path {
    pub(crate) const EMPTY: Self = Path(Vec::new());

    /// `out << path`
    fn write_to(&self, out: &mut OStream) {
        for element in &self.0 {
            out.put(b'['); // Throws
            element.write_to(out); // Throws
            out.put(b']'); // Throws
        }
    }

    /// `path[0] = col_key`. The path must not be empty.
    pub(crate) fn set_column(&mut self, col_key: i64) {
        self.0[0] = PathElement::Column(col_key);
    }

    /// `path[0] = PathElement(key)`, where the first element is a column.
    pub(crate) fn set_first_key(&mut self, key: &[u8]) {
        let first = &mut self.0[0];
        assert!(first.as_column().is_some());
        *first = PathElement::Key(key.to_vec()); // Throws
    }

    /// `erase(begin())`. The path must not be empty.
    pub(crate) fn erase_first(&mut self) {
        assert!(!self.0.is_empty(), "the path is not empty");
        self.0.remove(0);
    }

    pub(crate) fn as_slice(&self) -> &[PathElement] {
        &self.0
    }

    /// `emplace_back(col_key)`
    pub(crate) fn push_column(&mut self, col_key: i64) {
        self.0.push(PathElement::Column(col_key)); // Throws
    }

    /// `push_back(key)`
    pub(crate) fn push_back_key(&mut self, key: &[u8]) {
        self.push_key(key); // Throws
    }

    /// `emplace_back(ndx)`
    pub(crate) fn push_index(&mut self, ndx: usize) {
        self.0.push(PathElement::Index(ndx)); // Throws
    }

    /// `emplace_back(key)`
    pub(crate) fn push_key(&mut self, key: &[u8]) {
        self.0.push(PathElement::Key(key.to_vec())); // Throws
    }
}

/// `FullPath`
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FullPath {
    pub(crate) top_table: u32,
    pub(crate) top_objkey: i64,
    pub(crate) path_from_top: Path,
}
impl FullPath {
    /// `{TableKey(), ObjKey(), {}}`
    pub(crate) const EMPTY: Self = FullPath { top_table: 0x7fff_ffff, top_objkey: -1, path_from_top: Path::EMPTY };
}

impl Print for PathElement {
    fn print(&self, out: &mut OStream) {
        self.write_to(out);
    }
}

impl Print for Path {
    fn print(&self, out: &mut OStream) {
        self.write_to(out);
    }
}

