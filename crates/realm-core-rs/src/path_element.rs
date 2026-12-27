//! `realm::PathElement`: a step in a path to a nested collection.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of, ManuallyDrop};

use crate::abi::layout as L;
use crate::libstdcxx::StdString;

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

    pub(crate) fn as_ptr(&self) -> *const u8 {
        (&raw const *self).cast()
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
