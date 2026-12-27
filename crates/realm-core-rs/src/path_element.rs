//! `realm::PathElement`: a step in a path to a nested collection.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of, ManuallyDrop};

use crate::abi::layout as L;
use crate::dictionary::nested::{path_dispose, path_emplace_back_index};
use crate::libstdcxx::{StdString, StdVec};
use crate::to_string::OStream;

#[repr(C)]
union Value {
    index: usize,
    /// Only the type `Key` has this.
    key: ManuallyDrop<StdString>,
}

/// It is only used by reference, because a key must stay in place.
#[repr(C)]
pub(crate) struct PathElement {
    value: Value,
    element_type: i32,
}
const _: () = {
    assert!(size_of::<PathElement>() == L::PathElement_SIZE);
    assert!(offset_of!(PathElement, value) == L::PathElement_int_val);
    assert!(offset_of!(PathElement, value) == L::PathElement_string_val);
    assert!(offset_of!(PathElement, element_type) == L::PathElement_m_type);
};

impl PathElement {
    /// `PathElement()`: all elements.
    pub(crate) const ALL: Self =
        PathElement { value: Value { index: usize::MAX }, element_type: L::PathElement_Type_all };

    /// `PathElement(size_t)`.
    pub(crate) const fn index(index: usize) -> Self {
        PathElement { value: Value { index }, element_type: L::PathElement_Type_index }
    }

    /// Runs `f` with a `PathElement(const std::string&)`.
    pub(crate) fn with_key<R>(key: &[u8], f: impl FnOnce(&PathElement) -> R) -> R {
        let mut element = PathElement::index(0);
        // SAFETY: the union has room for the string, and `element` stays in place.
        unsafe { StdString::construct_from((&raw mut element.value.key).cast(), key) }; // Throws
        element.element_type = L::PathElement_Type_key;
        f(&element) // Throws
    }

    /// `get_ndx()`, for an element that is an index.
    pub(crate) fn get_index(&self) -> usize {
        assert!(self.element_type == L::PathElement_Type_index, "the path element is an index");
        // SAFETY: an element of this type has an index.
        unsafe { self.value.index }
    }

    pub(crate) fn as_ptr(&self) -> *const u8 {
        (&raw const *self).cast()
    }

    /// `out << *this`
    pub(crate) fn write_to(&self, out: &mut OStream) {
        // SAFETY: the type says which member of the union is constructed. An index and a column
        // key are both one word.
        let (index, key) = unsafe {
            match self.element_type == L::PathElement_Type_key {
                true => (0, self.value.key.as_bytes()),
                false => (self.value.index, &[][..]),
            }
        };
        // Throws
        match self.element_type {
            L::PathElement_Type_column => out.write(b"ColKey(").long(index as i64).write(b")"),
            L::PathElement_Type_key => out.write(b"'").write(key).write(b"'"),
            L::PathElement_Type_index => match index {
                0 => out.write(b"FIRST"),
                usize::MAX => out.write(b"LAST"),
                _ => out.ulong(index as u64),
            },
            L::PathElement_Type_all => out.put(b'*'),
            _ => out,
        };
    }
}

impl Drop for PathElement {
    fn drop(&mut self) {
        if self.element_type == L::PathElement_Type_key {
            // SAFETY: an element of this type has a constructed string.
            unsafe { StdString::destroy((&raw mut self.value.key).cast()) }
        }
    }
}

/// `Path`: a `std::vector<PathElement>`, with its elements.
#[repr(transparent)]
pub(crate) struct Path(StdVec<PathElement>);

impl Path {
    pub(crate) const EMPTY: Self = Path(StdVec::EMPTY);

    fn as_mut_ptr(&mut self) -> *mut u8 {
        (&raw mut *self).cast()
    }

    /// `emplace_back(ndx)`
    pub(crate) fn push_index(&mut self, ndx: usize) {
        // SAFETY: this is a `std::vector<PathElement>`.
        unsafe { path_emplace_back_index(self.as_mut_ptr(), ndx) } // Throws
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        // SAFETY: this is a `std::vector<PathElement>`, which is not used again.
        unsafe { path_dispose(self.as_mut_ptr()) }
    }
}

/// `FullPath`
#[repr(C)]
pub(crate) struct FullPath {
    top_table: u32,
    top_objkey: i64,
    pub(crate) path_from_top: Path,
}
impl FullPath {
    /// `{TableKey(), ObjKey(), {}}`
    pub(crate) const EMPTY: Self = FullPath { top_table: 0x7fff_ffff, top_objkey: -1, path_from_top: Path::EMPTY };
}
const _: () = {
    assert!(size_of::<FullPath>() == L::FullPath_SIZE);
    assert!(offset_of!(FullPath, top_objkey) == L::FullPath_top_objkey);
    assert!(offset_of!(FullPath, path_from_top) == L::FullPath_path_from_top);
};
