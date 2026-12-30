//! `PathElement` and `ExtendedColumnKey` as the expressions keep them.

/// `PathElement`
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) enum Elem {
    /// Every element of a collection (`*`), which is also the default.
    #[default]
    All,
    /// A key of a dictionary.
    Key(Box<[u8]>),
    /// An index of a list. `usize::MAX` is the last one.
    Index(usize),
}

impl Elem {
    /// `operator<<(std::ostream&, const PathElement&)`
    pub(crate) fn text(&self) -> Vec<u8> {
        match self {
            Elem::Key(key) => [&b"'"[..], key, b"'"].concat(),
            Elem::Index(0) => b"FIRST".to_vec(),
            Elem::Index(usize::MAX) => b"LAST".to_vec(),
            Elem::Index(index) => index.to_string().into_bytes(),
            Elem::All => b"*".to_vec(),
        }
    }
}

/// `ExtendedColumnKey`: a column, and the element of it that is meant.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct ColumnKey {
    pub(crate) col: i64,
    pub(crate) index: Elem,
}

impl ColumnKey {

    pub(crate) fn has_index(&self) -> bool {
        self.index != Elem::All
    }

}
