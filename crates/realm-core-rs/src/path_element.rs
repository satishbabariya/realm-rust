//! `realm::PathElement`: a step in a path to a nested collection.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of, ManuallyDrop};
use core::ptr::addr_of_mut;

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::{StdString, StdVec};
use crate::printable::Print;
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

    /// `PathElement(ColKey)`.
    pub(crate) const fn column(col_key: i64) -> Self {
        PathElement { value: Value { index: col_key as usize }, element_type: L::PathElement_Type_column }
    }

    /// `PathElement(StringData)`
    ///
    /// # Safety
    /// `this` must be writable. The element must stay in place.
    pub(crate) unsafe fn construct_key(this: *mut Self, key: &[u8]) {
        // SAFETY: same contract. The union has room for the string.
        unsafe {
            StdString::construct_from(addr_of_mut!((*this).value).cast(), key); // Throws
            addr_of_mut!((*this).element_type).write(L::PathElement_Type_key);
        }
    }

    /// `PathElement(PathElement&&)`, then the destructor of `src`.
    ///
    /// # Safety
    /// `this` must be writable, and `src` an element that is not used again. The new element must
    /// stay in place.
    unsafe fn relocate(this: *mut Self, src: *mut Self) {
        // SAFETY: same contract. The type says whether there is a string.
        unsafe {
            if (*src).element_type == L::PathElement_Type_key {
                StdString::move_construct(addr_of_mut!((*this).value).cast(), addr_of_mut!((*src).value).cast());
                addr_of_mut!((*this).element_type).write(L::PathElement_Type_key);
                src.drop_in_place();
            } else {
                this.copy_from_nonoverlapping(src, 1);
            }
        }
    }

    /// Runs `f` with a `PathElement(const std::string&)`.
    pub(crate) fn with_key<R>(key: &[u8], f: impl FnOnce(&PathElement) -> R) -> R {
        let mut element = PathElement::index(0);
        // SAFETY: an index has nothing to destroy. The element stays in place.
        unsafe { Self::construct_key(&mut element, key) }; // Throws
        f(&element) // Throws
    }

    /// As [`with_key`](Self::with_key), but with a copy of a copy of the element. The function in C++
    /// that finds an element by its index makes a temporary, assigns it, and returns it in a pair.
    pub(crate) fn with_copied_key<R>(key: &[u8], f: impl FnOnce(&PathElement) -> R) -> R {
        let mut pair = PathElement::index(0);
        {
            let mut local = PathElement::index(0);
            // SAFETY: an index has nothing to destroy. The elements stay in place.
            unsafe {
                Self::with_key(key, |temporary| Self::construct_key(&mut local, temporary.get_key())); // Throws
                Self::construct_key(&mut pair, local.get_key()); // Throws
            }
        }
        f(&pair) // Throws
    }

    /// `get_col_key()`, if this is a column.
    pub(crate) fn as_column(&self) -> Option<i64> {
        if self.element_type != L::PathElement_Type_column {
            return None;
        }
        // SAFETY: an element of this type has a column key, which is one word.
        Some(unsafe { self.value.index } as i64)
    }

    /// `get_key()`, for an element that is a key.
    pub(crate) fn get_key(&self) -> &[u8] {
        assert!(self.element_type == L::PathElement_Type_key, "the path element is a key");
        // SAFETY: an element of this type has a constructed string.
        unsafe { self.value.key.as_bytes() }
    }

    /// `get_ndx()`, for an element that is an index.
    pub(crate) fn get_index(&self) -> usize {
        assert!(self.element_type == L::PathElement_Type_index, "the path element is an index");
        // SAFETY: an element of this type has an index.
        unsafe { self.value.index }
    }

    /// The key, if this is one.
    pub(crate) fn as_key(&self) -> Option<&[u8]> {
        (self.element_type == L::PathElement_Type_key).then(|| self.get_key())
    }

    /// The index, if this is one.
    pub(crate) fn as_index(&self) -> Option<usize> {
        (self.element_type == L::PathElement_Type_index).then(|| self.get_index())
    }

    /// Whether this is for all elements.
    pub(crate) fn is_all(&self) -> bool {
        self.element_type == L::PathElement_Type_all
    }

    /// `operator=(const PathElement&)`
    fn copy_assign(&mut self, other: &PathElement) {
        let Some(key) = other.as_key() else {
            // SAFETY: only a key has more than one word, and this has a word.
            let index = unsafe { other.value.index };
            *self = PathElement { value: Value { index }, element_type: other.element_type };
            return;
        };
        // SAFETY: the type says whether there is a string. If not, there is nothing to destroy.
        unsafe {
            if self.element_type == L::PathElement_Type_key {
                (*self.value.key).assign(key); // Throws
            } else {
                Self::construct_key(self, key); // Throws
            }
        }
    }

    /// `out << *this`
    fn write_to(&self, out: &mut OStream) {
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

    /// `emplace_back(..)`, with `construct` as the constructor. A new buffer is allocated before that.
    ///
    /// # Safety
    /// `construct` must construct an element at its argument.
    unsafe fn emplace_back(&mut self, construct: impl FnOnce(*mut PathElement)) {
        struct Buffer(*mut PathElement, usize);
        impl Drop for Buffer {
            fn drop(&mut self) {
                // SAFETY: the buffer is from `operator new`, with this size.
                unsafe { operator_delete(self.0.cast(), self.1 * size_of::<PathElement>()) }
            }
        }
        let len = self.0.len();
        if !self.0.is_full() {
            // SAFETY: same contract. The vector has room for one more element.
            unsafe {
                construct(self.0.end()); // Throws
                self.0.grow_by_one();
            }
            return;
        }
        let capacity = len + len.max(1);
        // SAFETY: same contract. The new buffer has room for one more element than there are. The
        // old ones are not used again.
        unsafe {
            let begin = operator_new(capacity * size_of::<PathElement>()).cast::<PathElement>(); // Throws
            let buffer = Buffer(begin, capacity);
            construct(begin.add(len)); // Throws
            core::mem::forget(buffer);
            for ndx in 0..len {
                PathElement::relocate(begin.add(ndx), self.0.begin().add(ndx));
            }
            self.free_buffer();
            self.0 = StdVec::from_raw_parts(begin, begin.add(len + 1), begin.add(capacity));
        }
    }

    /// Frees the buffer. The elements are not used again.
    fn free_buffer(&mut self) {
        let old = core::mem::replace(&mut self.0, StdVec::EMPTY);
        if !old.begin().is_null() {
            // SAFETY: the buffer is from `operator new`, with this size.
            unsafe { operator_delete(old.begin().cast(), old.capacity_bytes()) }
        }
    }

    /// `out << path`
    fn write_to(&self, out: &mut OStream) {
        for element in self.0.as_slice() {
            out.put(b'['); // Throws
            element.write_to(out); // Throws
            out.put(b']'); // Throws
        }
    }

    /// `path[0] = col_key`. The path must not be empty.
    pub(crate) fn set_column(&mut self, col_key: i64) {
        self.0.as_mut_slice()[0] = PathElement::column(col_key);
    }

    /// `path[0] = PathElement(key)`, where the first element is a column.
    pub(crate) fn set_first_key(&mut self, key: &[u8]) {
        let first = &mut self.0.as_mut_slice()[0];
        assert!(first.as_column().is_some());
        // SAFETY: a column has nothing to destroy. The element moves only by `relocate`.
        PathElement::with_key(key, |temporary| unsafe { PathElement::construct_key(first, temporary.get_key()) });
        // Throws
    }

    /// `erase(begin())`: C++ copies the other elements, because they have no move assignment.
    pub(crate) fn erase_first(&mut self) {
        let elements = self.0.as_mut_slice();
        for ndx in 1..elements.len() {
            let (before, after) = elements.split_at_mut(ndx);
            before[ndx - 1].copy_assign(&after[0]); // Throws
        }
        let last = elements.last_mut().map(core::ptr::from_mut).expect("the path is not empty");
        // SAFETY: the vector gets shorter, so the element is not used again.
        unsafe {
            last.drop_in_place();
            self.0.end = last;
        }
    }

    pub(crate) fn as_slice(&self) -> &[PathElement] {
        self.0.as_slice()
    }

    /// `emplace_back(col_key)`
    pub(crate) fn push_column(&mut self, col_key: i64) {
        // SAFETY: this constructs an element.
        unsafe { self.emplace_back(|this| this.write(PathElement::column(col_key))) } // Throws
    }

    /// `push_back(key)`: the element is made before a new buffer is allocated.
    pub(crate) fn push_back_key(&mut self, key: &[u8]) {
        let mut element = PathElement::index(0);
        // SAFETY: an index has nothing to destroy. The element stays in place, and is not used after
        // it is relocated.
        unsafe {
            PathElement::construct_key(&mut element, key); // Throws
            self.emplace_back(|this| {
                PathElement::relocate(this, &mut element);
                core::ptr::write(&mut element, PathElement::index(0));
            }); // Throws
        }
    }

    /// `emplace_back(ndx)`
    pub(crate) fn push_index(&mut self, ndx: usize) {
        // SAFETY: this constructs an element.
        unsafe { self.emplace_back(|this| this.write(PathElement::index(ndx))) } // Throws
    }

    /// `push_back(PathElement::AllTag())`
    pub(crate) fn push_all(&mut self) {
        // SAFETY: this constructs an element.
        unsafe { self.emplace_back(|this| this.write(PathElement::ALL)) } // Throws
    }

    /// `emplace_back(key)`
    pub(crate) fn push_key(&mut self, key: &[u8]) {
        // SAFETY: this constructs an element, which moves only by `relocate`.
        unsafe { self.emplace_back(|this| PathElement::construct_key(this, key)) } // Throws
    }
}

impl Drop for Path {
    fn drop(&mut self) {
        // SAFETY: the vector has these elements, which are not used again.
        unsafe { core::ptr::from_mut(self.0.as_mut_slice()).drop_in_place() }
        self.free_buffer();
    }
}

/// `FullPath`
#[repr(C)]
pub(crate) struct FullPath {
    pub(crate) top_table: u32,
    pub(crate) top_objkey: i64,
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
