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

use core::cell::UnsafeCell;

use crate::abi::layout as L;
use crate::alloc::AllocRef;
use crate::node::{create_node, Node, Place};
use crate::unsigned_ints as ints;

/// The accessor of a node with unsigned integers. It makes the same promises as an [`Array`](crate::array::Array).
struct ArrayUnsigned {
    node: Node,
    /// The bits of an element.
    width: u8,
}

impl ArrayUnsigned {
    /// Attaches the array to the node `ref`.
    ///
    /// # Safety
    /// `ref` must be that of a node of this class in the allocator of the array.
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.node.attach(self.node.allocator().node(r#ref)) };
        self.width = self.node.header().width() as u8;
    }

    /// The bytes of the elements.
    #[inline]
    fn payload(&self) -> &[u8] {
        self.node.payload(self.width.into())
    }

    fn get(&self, ndx: usize) -> u64 {
        assert!(ndx < self.node.len());
        ints::get(self.payload(), self.width, ndx)
    }

    /// Makes the array writable, with room for `len` elements of `width`.
    fn alloc(&mut self, len: usize, width: u8) {
        let payload_len = self.node.header().payload_len(len, width.into());
        self.node.alloc(payload_len, len, width.into()); // Throws
        self.width = width;
    }

    fn set(&mut self, ndx: usize, value: u64) {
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

    fn insert(&mut self, ndx: usize, value: u64) {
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

    fn remove(&mut self, ndx: usize) {
        let (len, bytes) = (self.node.len(), usize::from(self.width / 8));
        assert!(ndx < len);
        self.node.payload_mut().copy_within((ndx + 1) * bytes..len * bytes, ndx * bytes); // Throws
        self.node.set_len(len - 1);
    }

    fn truncate(&mut self, len: usize) {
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
}

/// An array of unsigned integers that other pointers reach while a shared reference to it exists.
/// The methods panic if it is not attached or an index is out of range. None returns a reference into the array, so it
/// can change between any two calls.
#[repr(transparent)]
pub(crate) struct UnsignedCell(UnsafeCell<ArrayUnsigned>);

impl UnsignedCell {
    /// `ArrayUnsigned(alloc)`
    pub(crate) const fn new(alloc: AllocRef) -> Self {
        UnsignedCell(UnsafeCell::new(ArrayUnsigned { node: Node::new(alloc), width: 0 }))
    }

    #[inline]
    fn array(&self) -> &ArrayUnsigned {
        // SAFETY: the callers do nothing that changes the array while they use this.
        unsafe { &*self.0.get() }
    }

    /// Runs `change`, which must only use this array through its argument. Its parent is another array.
    #[inline]
    fn change<R>(&self, change: impl FnOnce(&mut ArrayUnsigned) -> R) -> R {
        // SAFETY: the array is used in no other way until `change` returns.
        change(unsafe { &mut *self.0.get() })
    }

    /// `set_parent(parent, ndx_in_parent)`
    pub(crate) fn set_parent(&self, place: Place) {
        self.change(|array| array.node.set_parent(place))
    }

    /// `init_from_ref(ref)`
    ///
    /// # Safety
    /// `ref` must be that of a node of this class in the allocator of the array.
    pub(crate) unsafe fn init_from_ref(&self, r#ref: usize) {
        // SAFETY: same contract.
        self.change(|array| unsafe { array.init_from_ref(r#ref) })
    }

    /// `create(len, max)`: attaches the array to a new node, for values up to `max`.
    pub(crate) fn create(&self, len: usize, max: u64) {
        let width = ints::bit_width(max).into();
        let mem = create_node(self.array().node.allocator(), L::NodeHeader_wtype_Bits, width, len); // Throws
        // SAFETY: this is a new node.
        unsafe { self.init_from_ref(mem.r#ref) }
    }

    pub(crate) fn detach(&self) {
        self.change(|array| array.node.detach())
    }

    pub(crate) fn is_attached(&self) -> bool {
        self.array().node.is_attached()
    }

    pub(crate) fn len(&self) -> usize {
        self.array().node.len()
    }

    /// `get_ref()`
    pub(crate) fn node_ref(&self) -> usize {
        self.array().node.node_ref()
    }

    pub(crate) fn get(&self, ndx: usize) -> u64 {
        self.array().get(ndx)
    }

    pub(crate) fn set(&self, ndx: usize, value: u64) {
        self.change(|array| array.set(ndx, value)) // Throws
    }

    pub(crate) fn insert(&self, ndx: usize, value: u64) {
        self.change(|array| array.insert(ndx, value)) // Throws
    }

    /// `add(value)`
    pub(crate) fn push(&self, value: u64) {
        self.insert(self.len(), value) // Throws
    }

    /// `erase(ndx)`
    pub(crate) fn remove(&self, ndx: usize) {
        self.change(|array| array.remove(ndx)) // Throws
    }

    pub(crate) fn truncate(&self, len: usize) {
        self.change(|array| array.truncate(len)) // Throws
    }

    /// The index of the first element that is not below `value`. The array must be sorted.
    pub(crate) fn lower_bound(&self, value: u64) -> usize {
        self.array().bound(value, |v, value| v < value, |v, value| v < value)
    }

    /// The index of the first element above `value`. The array must be sorted.
    pub(crate) fn upper_bound(&self, value: u64) -> usize {
        self.array().bound(value, |v, value| v <= value, |v, value| v <= value)
    }

    /// `update_parent()`: gives the parent the ref of this array.
    pub(crate) fn update_parent(&self) {
        self.change(|array| array.node.update_parent()) // Throws
    }

    /// `adjust(begin, size(), diff)`: adds `diff` to each element from `begin` on.
    pub(crate) fn adjust_from(&self, begin: usize, diff: i64) {
        for ndx in begin..self.len() {
            self.set(ndx, self.get(ndx).wrapping_add_signed(diff)); // Throws
        }
    }
}
