//! Port of `upstream/src/realm/array_unsigned.cpp`.
//!
//! `ArrayUnsigned` is a byte-aligned unsigned integer array
//! (widths 8/16/32/64) used for cluster keys and other compact unsigned
//! columns. Its width rules are its own, not `Array`'s:
//!
//! - `bit_width(v)` picks 8, 16, 32 or 64. It never picks a sub-byte width and
//!   it is not signed.
//! - The array widens when a value is above the greatest one for the current
//!   width. It never narrows, except that `truncate(0)` resets to width 8.
//! - `insert` with expansion rewrites every element at the new width, moving
//!   from the top down and then from the insertion point down.
//!
//! The width and the element bytes are both on disk.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::alloc::AllocRef;
use crate::node::{create_node, Node, Place};
use crate::unsigned_ints as ints;

/// The accessor of a node with unsigned integers. The methods panic if it is not
/// attached or an index is out of range.
pub(crate) struct ArrayUnsigned {
    node: Node,
    /// The bits of an element.
    width: u8,
}

impl ArrayUnsigned {
    /// `ArrayUnsigned(alloc)`
    pub(crate) const fn new(alloc: AllocRef) -> Self {
        ArrayUnsigned { node: Node::new(alloc), width: 0 }
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.node.is_attached()
    }

    pub(crate) fn detach(&mut self) {
        self.node.detach()
    }

    /// `get_ref()`
    pub(crate) fn node_ref(&self) -> usize {
        self.node.node_ref()
    }

    /// `set_parent(parent, ndx_in_parent)`
    pub(crate) fn set_parent(&mut self, place: Place) {
        self.node.set_parent(place)
    }

    /// `update_parent()`: gives the parent the ref of this array.
    pub(crate) fn update_parent(&mut self) {
        self.node.update_parent() // Throws
    }

    pub(crate) fn len(&self) -> usize {
        self.node.len()
    }

    /// Attaches the array to the node `ref`.
    ///
    /// # Safety
    /// `ref` must be that of a node of this class in the allocator of the array.
    pub(crate) unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.node.attach(self.node.allocator().node(r#ref)) };
        self.width = self.node.header().width() as u8;
    }

    /// The bytes of the elements.
    #[inline]
    fn payload(&self) -> &[u8] {
        self.node.payload(self.width.into())
    }

    pub(crate) fn get(&self, ndx: usize) -> u64 {
        assert!(ndx < self.node.len());
        ints::get(self.payload(), self.width, ndx)
    }

    /// Makes the array writable, with room for `len` elements of `width`.
    fn alloc(&mut self, len: usize, width: u8) {
        let payload_len = self.node.header().payload_len(len, width.into());
        self.node.alloc(payload_len, len, width.into()); // Throws
        self.width = width;
    }

    pub(crate) fn set(&mut self, ndx: usize, value: u64) {
        let (len, old_width) = (self.node.len(), self.width);
        assert!(ndx < len);
        self.node.copy_on_write(0); // Throws
        if value > ints::max_value(old_width) {
            let width = ints::bit_width(value);
            self.alloc(len, width); // Throws
            ints::widen(self.node.payload_mut(), old_width, width, len, None);
        }
        ints::set(self.node.payload_mut(), self.width, ndx, value);
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: u64) {
        let (old_len, old_width) = (self.node.len(), self.width);
        assert!(ndx <= old_len);
        let expand = value > ints::max_value(old_width);
        let width = if expand { ints::bit_width(value) } else { old_width };
        self.node.copy_on_write(0); // Throws
        self.alloc(old_len + 1, width); // Throws

        let payload = self.node.payload_mut();
        if expand {
            ints::widen(payload, old_width, width, old_len, Some(ndx));
        } else {
            let bytes = usize::from(width / 8);
            payload.copy_within(ndx * bytes..old_len * bytes, (ndx + 1) * bytes);
        }
        ints::set(payload, width, ndx, value);
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        let (len, bytes) = (self.node.len(), usize::from(self.width / 8));
        assert!(ndx < len);
        self.node.payload_mut().copy_within((ndx + 1) * bytes..len * bytes, ndx * bytes); // Throws
        self.node.set_len(len - 1);
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.node.len());
        // As in C++, the length is set first, so that only the elements that stay are copied.
        self.node.set_accessor_len(len);
        self.node.set_len(len); // Throws
        if len == 0 {
            self.node.header_mut().set_width(8);
            self.width = 8;
        }
    }

    /// The first element for which `go_right` is false. It gets each element and
    /// `value`, as signed integers if the width is below 8, as C++ compares them.
    fn bound(&self, value: u64, unsigned: fn(u64, u64) -> bool, signed: fn(i64, i64) -> bool) -> usize {
        let (payload, width, len) = (self.payload(), self.width, self.node.len());
        if width < 8 {
            return ints::partition_point(len, |i| signed(ints::get(payload, width, i) as i64, value as i64));
        }
        ints::partition_point(len, |i| unsigned(ints::get(payload, width, i), value))
    }

    /// `create(len, max)`: attaches the array to a new node, for values up to `max`.
    pub(crate) fn create(&mut self, len: usize, max: u64) {
        let width = ints::bit_width(max).into();
        let mem = create_node(self.node.allocator(), L::NodeHeader_wtype_Bits, width, len); // Throws
        // SAFETY: this is a new node.
        unsafe { self.init_from_ref(mem.r#ref) }
    }

    /// `add(value)`
    pub(crate) fn push(&mut self, value: u64) {
        self.insert(self.len(), value) // Throws
    }

    /// The index of the first element that is not below `value`. The array must be sorted.
    pub(crate) fn lower_bound(&self, value: u64) -> usize {
        self.bound(value, |v, value| v < value, |v, value| v < value)
    }

    /// The index of the first element above `value`. The array must be sorted.
    pub(crate) fn upper_bound(&self, value: u64) -> usize {
        self.bound(value, |v, value| v <= value, |v, value| v <= value)
    }

    /// `adjust(begin, size(), diff)`: adds `diff` to each element from `begin` on.
    pub(crate) fn adjust_from(&mut self, begin: usize, diff: i64) {
        for ndx in begin..self.len() {
            self.set(ndx, self.get(ndx).wrapping_add_signed(diff)); // Throws
        }
    }
}
