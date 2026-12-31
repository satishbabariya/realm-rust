//! Port of `realm/array.cpp`: the integer array that every node in a `.database`
//! file is built from.
//!
//! The format decisions made here:
//! - **element width**: `bit_width(v)` picks 0/1/2/4/8/16/32/64 bits. Widths are
//!   signed above 4 bits. An array only widens, either when `insert`/`set`
//!   meet a value that the width cannot hold or through
//!   `ensure_minimum_width`. Only `truncate(0)` drops the width back to 0.
//! - **bit packing**: widths below 8 pack little-endian within each byte.
//!   Widths of 8 bits and more are native little-endian integers.
//! - **create**: capacity is `max(calc_aligned_byte_size, initial_capacity)`.
//!   Data is filled only when the fill value is non-zero.
//! - **write**: a node is written with the checksum `"AAAA"`. With what is below it, the children
//!   go first, then a fresh copy of the node with the new refs. This is the compaction path behind
//!   every commit.
//!
//! The element packing itself is safe code in `format.rs`, and the memory of the node in `node.rs`.
//!
//! - [`Array`] is the accessor of a node with integers or refs.
//! - [`ArrayCell`] is one that changes through a shared reference.
//! - [`LocalArray`] is one with a parent that is borrowed.
//! - [`NodeView`] reads a node that nothing changes.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::Range;
use core::ptr::NonNull;
use core::slice;

use crate::abi::layout as L;
use crate::alloc::AllocRef;
pub(crate) use crate::format::HEADER_SIZE;
use crate::error::Error;
use crate::format::{self, with_width, Elements, Header};
pub(crate) use crate::node::{ArrayParent, Place};
use crate::node::{new_node, type_flags, Node};
use crate::output_stream::ArrayWriter;
use crate::throw::throw_runtime_error;
use crate::types::NodeRef;
pub(crate) use crate::types::MemRef;

// --- Nodes without an accessor -----------------------------------------------

/// The ref that an element of an array of refs is. Zero is an empty subtree and an odd value is a tagged integer: neither
/// is a ref.
#[inline]
fn as_ref(value: i64) -> Option<NodeRef> {
    // SAFETY: the callers have the value from an array of refs, whose allocator has the nodes.
    unsafe { NodeRef::if_ref(value as usize) }
}

/// The header of a node in `alloc`.
pub(crate) fn header_of(node: NodeRef, alloc: AllocRef) -> Header {
    // SAFETY: a node starts with its header.
    unsafe { alloc.node(node).addr().cast::<Header>().read() }
}

/// `static size_t Array::calc_aligned_byte_size(size_t size, int width)`. Throws
/// `std::overflow_error`.
fn calc_aligned_byte_size(size: usize, width: usize) -> usize {
    let max = usize::MAX & !7usize; // room for upwards 8-byte alignment
    let payload = if width < 8 { Some(size.div_ceil(8 / width)) } else { size.checked_mul(width / 8) };
    match payload {
        Some(payload) if payload <= max - HEADER_SIZE => (HEADER_SIZE + payload).next_multiple_of(8),
        _ => throw_runtime_error(b"Byte size overflow"),
    }
}

/// `static MemRef Array::create(Type, bool context_flag, WidthType, size_t
/// size, int_fast64_t value, Allocator&)`
pub(crate) fn create_static(
    r#type: i32,
    context_flag: bool,
    width_type: i32,
    size: usize,
    value: i64,
    alloc: AllocRef,
) -> MemRef {
    let (width, used) = if value != 0 {
        let width = format::bit_width(value);
        (width, calc_aligned_byte_size(size, width)) // Throws
    } else {
        (0, HEADER_SIZE)
    };
    let mut header = Header::new(width_type, width);
    let (inner, has_refs) = type_flags(r#type);
    header.set_type_flags(inner, has_refs);
    header.set_context_flag(context_flag);
    header.set_size(size);
    let (mem, payload) = new_node(alloc, header, used.max(L::Array_initial_capacity)); // Throws
    if value != 0 {
        for i in 0..size {
            format::set_w(payload, width, i, value);
        }
    }
    mem
}

/// `static void Array::destroy(ref_type, Allocator&)`: frees the node, but none below it.
///
/// # Safety
/// `ref` must be that of a node in `alloc` that is not used again.
pub(crate) unsafe fn destroy_ref(r#ref: NodeRef, alloc: AllocRef) {
    // SAFETY: same contract.
    unsafe { alloc.free(alloc.node(r#ref)) }
}

/// `static void Array::destroy_deep(ref_type, Allocator&)`: frees the node and those below it.
///
/// # Safety
/// As for [`destroy_ref`], also for the nodes below.
pub(crate) unsafe fn destroy_deep_ref(r#ref: NodeRef, alloc: AllocRef) {
    // SAFETY: same contract. A node of refs owns what they refer to.
    unsafe {
        let mem = alloc.node(r#ref);
        let node = NodeView::at(mem, alloc);
        if node.header.has_refs() {
            for child in node.elements().iter().filter_map(as_ref) {
                destroy_deep_ref(child, alloc);
            }
        }
        alloc.free(mem);
    }
}

/// `static ref_type Array::write(ref_type, Allocator&, ArrayWriterBase&, bool)`: writes the node and those below it.
/// Returns the ref that it has then, which is the same if `only_if_modified` is set and it is in the file already.
pub(crate) fn write_ref(
    r#ref: NodeRef,
    alloc: AllocRef,
    out: &dyn ArrayWriter,
    only_if_modified: bool,
) -> Result<usize, Error> {
    if only_if_modified && alloc.is_read_only(r#ref.get()) {
        return Ok(r#ref.get());
    }
    // SAFETY: writing changes no node.
    unsafe { NodeView::new(r#ref, alloc) }.write(out, only_if_modified)
}

/// A node that nothing changes during `'a`.
#[derive(Clone, Copy)]
pub(crate) struct NodeView<'a> {
    pub(crate) header: &'a Header,
    pub(crate) payload: &'a [u8],
    alloc: AllocRef,
}

impl<'a> NodeView<'a> {
    /// # Safety
    /// The node must be in `alloc`. Nothing changes it, or one below it, during `'a`.
    #[inline]
    pub(crate) unsafe fn new(r#ref: NodeRef, alloc: AllocRef) -> Self {
        // SAFETY: same contract.
        unsafe { Self::at(alloc.node(r#ref), alloc) }
    }

    /// # Safety
    /// As for [`new`](Self::new).
    #[inline]
    pub(crate) unsafe fn at(node: MemRef, alloc: AllocRef) -> Self {
        // SAFETY: same contract. The payload follows the header.
        unsafe {
            let header = &*node.addr().cast::<Header>();
            let len = header.byte_size() - HEADER_SIZE;
            NodeView { header, payload: slice::from_raw_parts(node.addr().add(HEADER_SIZE), len), alloc }
        }
    }

    pub(crate) fn allocator(self) -> AllocRef {
        self.alloc
    }

    pub(crate) fn elements(self) -> Elements<'a> {
        Elements::new(self.payload, self.header.width(), self.header.size())
    }

    /// The elements of a node that is that of an `ArrayUnsigned`.
    pub(crate) fn unsigned_elements(self) -> crate::unsigned_ints::Elements<'a> {
        crate::unsigned_ints::Elements::new(self.payload, self.header.width() as u8, self.header.size())
    }

    /// As [`Array::child_at`].
    pub(crate) fn child_at(self, ndx: usize) -> NodeRef {
        assert!(self.header.has_refs() && ndx < self.header.size());
        as_ref(self.elements().get(ndx)).expect("the element is the ref of a node")
    }

    /// As [`Array::child`].
    pub(crate) fn child(self, ndx: usize) -> Option<NodeView<'a>> {
        assert!(self.header.has_refs() && ndx < self.header.size());
        // SAFETY: a node of refs owns what they refer to.
        as_ref(self.elements().get(ndx)).map(|r#ref| unsafe { NodeView::new(r#ref, self.alloc) })
    }

    /// The bytes of the node, with the header.
    fn bytes(self) -> &'a [u8] {
        // SAFETY: the payload follows the header in the same node.
        unsafe { slice::from_raw_parts((&raw const *self.header).cast(), HEADER_SIZE + self.payload.len()) }
    }

    /// Writes the node, and first those below it. Returns the ref that it has then.
    fn write(self, out: &dyn ArrayWriter, only_if_modified: bool) -> Result<usize, Error> {
        if !self.header.has_refs() {
            return out.write_array(self.bytes());
        }
        // A copy with the new refs.
        let mut copy = Array::new(AllocRef::heap());
        let is_inner = self.header.is_inner_bptree_node();
        let r#type = if is_inner { L::NodeHeader_type_InnerBptreeNode } else { L::NodeHeader_type_HasRefs };
        copy.create(r#type, self.header.context_flag(), 0, 0); // Throws
        let mut write_all = || {
            for value in self.elements().iter() {
                copy.push(match as_ref(value) {
                    Some(r#ref) => write_ref(r#ref, self.alloc, out, only_if_modified)? as i64,
                    None => value,
                }); // Throws
            }
            out.write_array(copy.view().bytes())
        };
        let written = write_all();
        copy.destroy();
        written
    }

    /// `_mem_usage(mem)`: the size of the node and of those below it.
    pub(crate) fn total_size(self) -> usize {
        let children = (0..if self.header.has_refs() { self.header.size() } else { 0 }).filter_map(|ndx| self.child(ndx));
        self.header.byte_size() + children.map(Self::total_size).sum::<usize>()
    }
}

// --- Array --------------------------------------------------------------------

/// The accessor of a node with integers or refs.
///
/// Its allocator is valid, its parent is null or alive, and its node is one of the allocator if it is attached. The methods
/// panic if it is not attached or an index is out of range.
pub(crate) struct Array {
    node: Node,
    /// The bits of an element, or its bytes if the width type of the node says so.
    width: u8,
    is_inner_bptree_node: bool,
    has_refs: bool,
    context_flag: bool,
}

impl Array {
    /// `Array(alloc)`: not attached.
    pub(crate) const fn new(alloc: AllocRef) -> Self {
        let node = Node::new(alloc);
        Array { node, width: 0, is_inner_bptree_node: false, has_refs: false, context_flag: false }
    }

    /// `Array(alloc)` with the allocator of this one.
    pub(crate) fn sibling(&self) -> Self {
        Self::new(self.allocator())
    }

    pub(crate) fn allocator(&self) -> AllocRef {
        self.node.allocator()
    }

    #[inline]
    pub(crate) fn is_attached(&self) -> bool {
        self.node.is_attached()
    }

    #[inline]
    pub(crate) fn detach(&mut self) {
        self.node.detach()
    }

    // --- The node

    /// `init_from_mem(mem)`
    #[inline]
    pub(crate) fn init_from_mem(&mut self, mem: MemRef) {
        // SAFETY: same contract.
        self.node.attach(mem);
        let header = self.node.header();
        self.width = header.width() as u8;
        self.is_inner_bptree_node = header.is_inner_bptree_node();
        self.has_refs = header.has_refs();
        self.context_flag = header.context_flag();
    }

    /// `init_from_ref(ref)`
    #[inline]
    pub(crate) fn init_from_ref(&mut self, r#ref: NodeRef) {
        self.init_from_mem(self.allocator().node(r#ref));
    }

    /// `init_from_parent()`: attaches the array to the ref that its parent has, which must not be 0.
    pub(crate) fn init_from_parent(&mut self) {
        self.init_from_ref(self.node.place().child().expect("the parent has the ref of a node"))
    }

    /// `create(type, context_flag, length, value)`: attaches the array to a new node.
    pub(crate) fn create(&mut self, r#type: i32, context_flag: bool, length: usize, value: i64) {
        let bits = L::NodeHeader_wtype_Bits;
        let mem = create_static(r#type, context_flag, bits, length, value, self.allocator()); // Throws
        self.init_from_mem(mem);
    }

    /// Attaches the array to a new node without elements, whose width counts what `wtype` says.
    pub(crate) fn create_empty(&mut self, wtype: i32) {
        let mem = create_static(L::NodeHeader_type_Normal, false, wtype, 0, 0, self.allocator()); // Throws
        self.init_from_mem(mem);
    }

    /// Attaches the array to a new node for elements of `width` bytes.
    pub(crate) fn create_wide(&mut self, width: usize) {
        let header = Header::new(L::NodeHeader_wtype_Multiply, width);
        let (mem, _) = new_node(self.allocator(), header, L::Node_initial_capacity); // Throws
        self.init_from_mem(mem);
    }

    /// `get_ref()`
    #[inline]
    pub(crate) fn node_ref(&self) -> usize {
        self.node.node_ref()
    }

    /// `get_mem()`: where the node is.
    pub(crate) fn mem(&self) -> MemRef {
        self.node.mem()
    }

    /// The node, for as long as it does not change.
    pub(crate) fn view(&self) -> NodeView<'_> {
        NodeView { header: self.node.header(), payload: self.payload(), alloc: self.allocator() }
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.node.is_read_only()
    }

    /// `copy_on_write()`
    pub(crate) fn copy_on_write(&mut self) {
        self.node.copy_on_write(0) // Throws
    }

    /// `destroy()`: frees the node, but none below it. Does nothing if the array is not attached.
    pub(crate) fn destroy(&mut self) {
        self.node.destroy()
    }

    /// `destroy_deep()`: frees the node and those below it. Does nothing if the array is not attached.
    pub(crate) fn destroy_deep(&mut self) {
        if self.is_attached() {
            self.destroy_children(0);
            self.destroy();
        }
    }

    /// Where the ref of the array is.
    pub(crate) fn parent(&self) -> Place {
        self.node.place()
    }

    /// `set_parent(parent, ndx_in_parent)`
    pub(crate) fn set_parent(&mut self, place: Place) {
        self.node.set_parent(place)
    }

    /// The place of the child `ndx` of this array.
    ///
    /// # Safety
    /// As for [`Place::new`].
    pub(crate) unsafe fn place(&mut self, ndx: usize) -> Place {
        let parent: *mut dyn ArrayParent = (&raw mut *self).cast::<ArrayCell>();
        // SAFETY: same contract. An `ArrayCell` is an array.
        unsafe { Place::new(NonNull::new_unchecked(parent), ndx) }
    }

    /// `update_parent()`: gives the parent the ref of this array.
    pub(crate) fn update_parent(&mut self) {
        self.node.update_parent() // Throws
    }

    // --- Reading

    /// `m_size`
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.node.len()
    }

    /// `m_width`
    pub(crate) fn width(&self) -> usize {
        self.width.into()
    }

    /// The least and the greatest integer that an element can have at this width.
    #[inline]
    pub(crate) fn bounds(&self) -> (i64, i64) {
        format::bounds_for_width(self.width())
    }

    #[inline]
    fn fits(&self, value: i64) -> bool {
        let (least, greatest) = self.bounds();
        (least..=greatest).contains(&value)
    }

    pub(crate) fn context_flag(&self) -> bool {
        self.context_flag
    }

    #[inline]
    pub(crate) fn elements(&self) -> Elements<'_> {
        Elements::new(self.payload(), self.width(), self.len())
    }

    /// The bytes of the elements, and those that make them a multiple of 8.
    #[inline]
    pub(crate) fn payload(&self) -> &[u8] {
        self.node.payload(self.width())
    }

    #[inline]
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        assert!(ndx < self.len());
        with_width!(self.width(), W => {
            let at = format::locate::<W>(ndx);
            // SAFETY: these are bytes of an element that the node has. It does not change while they are borrowed.
            let bytes = unsafe { slice::from_raw_parts(self.node.data().as_ptr().add(at.offset), at.len) };
            format::get::<W>(bytes, at.index)
        })
    }

    /// `get_as_ref`.
    #[inline]
    pub(crate) fn get_ref(&self, ndx: usize) -> usize {
        self.get(ndx) as usize
    }

    /// The ref of a node that the element is, or `None` if it is 0 or a tagged integer.
    #[inline]
    pub(crate) fn node_at(&self, ndx: usize) -> Option<NodeRef> {
        assert!(self.has_refs);
        as_ref(self.get(ndx))
    }

    /// The ref of a node, which the element must be.
    #[inline]
    pub(crate) fn child_at(&self, ndx: usize) -> NodeRef {
        self.node_at(ndx).expect("the element is the ref of a node")
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: i64, range: Range<usize>) -> Option<usize> {
        self.elements().find_first(value, range)
    }

    /// The node whose ref the element is. The caller must replace the element or remove it.
    pub(crate) fn disown(&mut self, ndx: usize) -> Option<OwnedNode> {
        assert!(self.has_refs);
        // SAFETY: an array of refs owns what they refer to.
        as_ref(self.get(ndx)).map(|r#ref| unsafe { OwnedNode::new(r#ref, self.allocator()) })
    }

    /// The node whose ref the element is, or `None` if it is 0 or a tagged integer.
    pub(crate) fn child(&self, ndx: usize) -> Option<NodeView<'_>> {
        assert!(self.has_refs);
        // SAFETY: an array of refs owns what they refer to, and does not change while it is borrowed.
        as_ref(self.get(ndx)).map(|r#ref| unsafe { NodeView::new(r#ref, self.allocator()) })
    }

    // --- Changing

    /// `alloc(len, width)`: the array gets this length and width. The caller must write the elements then.
    #[inline]
    pub(crate) fn alloc(&mut self, len: usize, width: usize) {
        let payload_len = self.node.header().payload_len(len, width);
        self.alloc_payload(payload_len, len, width) // Throws
    }

    /// As [`alloc`](Self::alloc), with room for at least `payload_len` bytes, which must be enough for the elements.
    pub(crate) fn alloc_payload(&mut self, payload_len: usize, len: usize, width: usize) {
        self.node.alloc(payload_len, len, width); // Throws
        self.width = width as u8;
    }

    /// All bytes of the node, after [`copy_on_write`](Self::copy_on_write). Those that no element uses have what was in the
    /// memory before.
    #[inline]
    pub(crate) fn payload_mut(&mut self) -> &mut [u8] {
        self.node.payload_mut() // Throws
    }

    /// Sets the length, which must not need more bytes than the node has.
    #[inline]
    pub(crate) fn set_len(&mut self, len: usize) {
        self.node.set_len(len) // Throws
    }

    /// `set_type(type)`
    pub(crate) fn set_type(&mut self, r#type: i32) {
        let (inner, has_refs) = type_flags(r#type);
        self.node.header_mut().set_type_flags(inner, has_refs); // Throws
        (self.is_inner_bptree_node, self.has_refs) = (inner, has_refs);
    }

    /// `set_context_flag(value)`
    pub(crate) fn set_context_flag(&mut self, value: bool) {
        if self.context_flag != value {
            self.node.header_mut().set_context_flag(value); // Throws
            self.context_flag = value;
        }
    }

    /// `set`. In an array of refs, `value` must be 0, a tagged integer or a valid ref.
    pub(crate) fn set(&mut self, ndx: usize, value: i64) {
        if self.get(ndx) == value {
            return;
        }
        self.copy_on_write(); // Throws
        self.ensure_minimum_width(value); // Throws
        let width = self.width();
        format::set_w(self.payload_mut(), width, ndx, value);
    }

    /// `insert`. The value is as for [`Self::set`].
    pub(crate) fn insert(&mut self, ndx: usize, value: i64) {
        let (old_len, old_width) = (self.len(), self.width());
        assert!(ndx <= old_len);
        let expand = !self.fits(value);
        let width = if expand { format::bit_width(value) } else { old_width };
        self.alloc(old_len + 1, width); // Throws
        let payload = self.payload_mut();

        // Move the values above the insertion point, and make them wider if needed.
        if expand || old_width < 8 {
            format::widen(payload, old_width, width, ndx..old_len, 1);
        } else {
            let bytes = old_width / 8;
            payload.copy_within(ndx * bytes..old_len * bytes, (ndx + 1) * bytes);
        }
        format::set_w(payload, width, ndx, value);
        if expand {
            format::widen(payload, old_width, width, 0..ndx, 0);
        }
    }

    /// `add(value)`. The value is as for [`Self::set`].
    #[inline]
    pub(crate) fn push(&mut self, value: i64) {
        self.insert(self.len(), value) // Throws
    }

    /// `erase`.
    pub(crate) fn remove(&mut self, ndx: usize) {
        self.remove_range(ndx..ndx + 1) // Throws
    }

    /// `erase(begin, end)`
    pub(crate) fn remove_range(&mut self, range: Range<usize>) {
        let (len, width) = (self.len(), self.width());
        assert!(range.start <= range.end && range.end <= len);
        if range.is_empty() {
            return;
        }
        let bits = if self.node.header().is_multiply() { width * 8 } else { width };
        let payload = self.payload_mut(); // Throws
        if bits < 8 {
            format::copy_down(payload, width, range.end..len, range.start);
        } else {
            let bytes = bits / 8;
            payload.copy_within(range.end * bytes..len * bytes, range.start * bytes);
        }
        self.set_len(len - range.len());
    }

    /// `truncate(len)`: nothing below the array is freed.
    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len());
        if len == self.len() {
            return;
        }
        self.set_len(len); // Throws
        // A fully cleared array drops back to width 0.
        if len == 0 {
            self.node.header_mut().clear_width();
            self.width = 0;
        }
    }

    /// `truncate_and_destroy_children(len)`
    pub(crate) fn truncate_deep(&mut self, len: usize) {
        assert!(len <= self.len());
        if len != self.len() {
            self.copy_on_write(); // Throws
            self.destroy_children(len);
            self.truncate(len); // Throws
        }
    }

    /// `void Array::destroy_children(size_t offset) noexcept`. The caller must remove these elements.
    fn destroy_children(&mut self, offset: usize) {
        if self.has_refs {
            for ndx in offset..self.len() {
                drop(self.disown(ndx));
            }
        }
    }

    /// `move(dst, ndx)`: moves the elements from `ndx` to the end of `dst`.
    pub(crate) fn move_to(&mut self, dst: &mut Array, ndx: usize) {
        assert!(ndx <= self.len());
        let dest_begin = dst.len();
        dst.copy_on_write(); // Throws
        dst.ensure_minimum_width(self.bounds().1); // Throws
        let width = dst.width();
        dst.alloc(dest_begin + (self.len() - ndx), width); // Throws

        format::copy_to(self.elements(), ndx..self.len(), dst.payload_mut(), width, dest_begin);
        self.truncate(ndx); // Throws
    }

    /// `ensure_minimum_width(value)`: makes the elements wide enough for `value`.
    pub(crate) fn ensure_minimum_width(&mut self, value: i64) {
        if self.fits(value) {
            return;
        }
        let (len, old_width, width) = (self.len(), self.width(), format::bit_width(value));
        self.alloc(len, width); // Throws
        format::widen(self.payload_mut(), old_width, width, 0..len, 0);
    }
}

// --- ArrayCell ------------------------------------------------------------------

/// An [`Array`] that other pointers reach while a shared reference to it exists.
/// It makes the promises of [`Array`]. No method returns a reference into the array, so it can
/// change between any two calls.
#[repr(transparent)]
pub(crate) struct ArrayCell(UnsafeCell<Array>);

impl ArrayCell {
    /// An accessor that is not attached.
    pub(crate) const fn new(alloc: AllocRef) -> Self {
        ArrayCell(UnsafeCell::new(Array::new(alloc)))
    }

    /// `Array(alloc)` with the allocator of this one.
    pub(crate) fn sibling(&self) -> LocalArray<'static> {
        LocalArray::new(self.allocator())
    }

    #[inline]
    fn array(&self) -> &Array {
        // SAFETY: the callers do nothing that changes the array while they use this.
        unsafe { &*self.0.get() }
    }

    /// Runs `change`, which must only use this array through its argument. An array is not its own
    /// ancestor, so telling its parent of a change does not come back to it.
    #[inline]
    fn change<R>(&self, change: impl FnOnce(&mut Array) -> R) -> R {
        // SAFETY: the array is used in no other way until `change` returns.
        change(unsafe { &mut *self.0.get() })
    }

    /// The place of the child `ndx` of an array that is never deleted.
    pub(crate) fn static_place(&'static self, ndx: usize) -> Place {
        // SAFETY: the array stays valid. What element `ndx` is the ref of is up to those who set it.
        unsafe { self.place(ndx) }
    }

    /// The place of the child `ndx` of this array.
    ///
    /// # Safety
    /// As for [`Place::new`].
    pub(crate) unsafe fn place(&self, ndx: usize) -> Place {
        let parent: &dyn ArrayParent = self;
        // SAFETY: same contract.
        unsafe { Place::new(NonNull::from(parent), ndx) }
    }

    pub(crate) fn allocator(&self) -> AllocRef {
        self.array().allocator()
    }

    #[inline]
    pub(crate) fn is_attached(&self) -> bool {
        self.array().is_attached()
    }

    #[inline]
    pub(crate) fn detach(&self) {
        self.change(Array::detach)
    }

    /// Where the ref of the array is.
    pub(crate) fn parent(&self) -> Place {
        self.array().parent()
    }

    /// The parent, if it is a group.
    #[cfg(not(test))]
    pub(crate) fn parent_group(&self) -> Option<&crate::group::Group> {
        self.array().node.parent_group()
    }

    /// `set_parent(parent, ndx_in_parent)`
    pub(crate) fn set_parent(&self, place: Place) {
        self.change(|array| array.set_parent(place))
    }

    /// As [`Array::init_from_mem`].
    pub(crate) fn init_from_mem(&self, mem: MemRef) {
        self.change(|array| array.init_from_mem(mem))
    }

    /// As [`Array::init_from_ref`].
    pub(crate) fn init_from_ref(&self, r#ref: NodeRef) {
        self.change(|array| array.init_from_ref(r#ref))
    }

    /// As [`Array::init_from_parent`].
    pub(crate) fn init_from_parent(&self) {
        self.change(Array::init_from_parent)
    }

    /// As [`Array::create`].
    pub(crate) fn create(&self, r#type: i32, context_flag: bool, length: usize, value: i64) {
        self.change(|array| array.create(r#type, context_flag, length, value)) // Throws
    }

    /// As [`Array::create_empty`].
    pub(crate) fn create_empty(&self, wtype: i32) {
        self.change(|array| array.create_empty(wtype)) // Throws
    }

    /// `m_size`
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.array().len()
    }

    #[inline]
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        self.array().get(ndx)
    }

    /// The element, if there is one at `ndx`.
    #[inline]
    pub(crate) fn try_get(&self, ndx: usize) -> Option<i64> {
        (ndx < self.len()).then(|| self.get(ndx))
    }

    /// `get_as_ref`.
    #[inline]
    pub(crate) fn get_ref(&self, ndx: usize) -> usize {
        self.array().get_ref(ndx)
    }

    /// As [`Array::node_at`].
    #[inline]
    pub(crate) fn node_at(&self, ndx: usize) -> Option<NodeRef> {
        self.array().node_at(ndx)
    }

    /// As [`Array::child_at`].
    #[inline]
    pub(crate) fn child_at(&self, ndx: usize) -> NodeRef {
        self.array().child_at(ndx)
    }

    /// As [`Array::disown`].
    pub(crate) fn disown(&self, ndx: usize) -> Option<OwnedNode> {
        self.change(|array| array.disown(ndx))
    }

    /// The integer at `ndx`, or `None` if there is a ref (or 0).
    #[inline]
    pub(crate) fn get_tagged(&self, ndx: usize) -> Option<u64> {
        let value = self.get(ndx) as u64;
        (value & 1 != 0).then_some(value >> 1)
    }

    /// [`Array::set`]
    #[inline]
    pub(crate) fn set(&self, ndx: usize, value: i64) {
        self.change(|array| array.set(ndx, value)) // Throws
    }

    /// Sets a tagged integer.
    #[inline]
    pub(crate) fn set_tagged(&self, ndx: usize, value: u64) {
        self.set(ndx, ((value << 1) | 1) as i64) // Throws
    }

    /// [`Array::insert`]
    #[inline]
    pub(crate) fn insert(&self, ndx: usize, value: i64) {
        self.change(|array| array.insert(ndx, value)) // Throws
    }

    /// `add`. The value is as for [`Array::set`].
    #[inline]
    pub(crate) fn push(&self, value: i64) {
        self.insert(self.len(), value) // Throws
    }

    /// [`Array::remove`]
    #[inline]
    pub(crate) fn remove(&self, ndx: usize) {
        self.change(|array| array.remove(ndx)) // Throws
    }

    /// `truncate(len)`
    pub(crate) fn truncate(&self, len: usize) {
        self.change(|array| array.truncate(len)) // Throws
    }

    /// As [`Array::truncate_deep`].
    pub(crate) fn truncate_deep(&self, len: usize) {
        self.change(|array| array.truncate_deep(len)) // Throws
    }

    /// `get_ref()`: the ref of the node.
    pub(crate) fn node_ref(&self) -> usize {
        self.array().node_ref()
    }

    /// `get_mem()`: where the node is.
    pub(crate) fn mem(&self) -> MemRef {
        self.array().mem()
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.array().is_read_only()
    }

    /// `find_first(value, begin)`
    pub(crate) fn find_first(&self, value: i64, begin: usize) -> Option<usize> {
        assert!(begin <= self.len());
        self.array().find(value, begin..self.len())
    }

    /// `get_byte_size()`: the size of the node with its header.
    pub(crate) fn byte_size(&self) -> usize {
        HEADER_SIZE + self.array().payload().len()
    }

    /// The size of the node and of those below it, with their headers.
    pub(crate) fn total_size(&self) -> usize {
        self.array().view().total_size()
    }

    /// Runs `f` with the bytes of the node, which must not change it.
    pub(crate) fn with_bytes<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        f(self.array().view().bytes())
    }

    /// As [`Array::ensure_minimum_width`].
    pub(crate) fn ensure_minimum_width(&self, value: i64) {
        self.change(|array| array.ensure_minimum_width(value)) // Throws
    }

    /// `upper_bound_int(value)`: the index of the first element that is greater, in a sorted array.
    pub(crate) fn upper_bound(&self, value: i64) -> usize {
        self.array().elements().partition_point(|element| element <= value)
    }

    /// `lower_bound_int(value)`: the index of the first element that is not less, in a sorted array.
    pub(crate) fn lower_bound(&self, value: i64) -> usize {
        self.array().elements().partition_point(|element| element < value)
    }

    /// The child `ndx`, if there is one, for a read. The array must not change while something uses it.
    pub(crate) fn child(&self, ndx: usize) -> Option<NodeView<'_>> {
        self.array().child(ndx)
    }

    /// `sum()`
    pub(crate) fn sum(&self) -> i64 {
        self.array().elements().sum(0..self.len())
    }

    pub(crate) fn has_refs(&self) -> bool {
        self.array().has_refs
    }

    /// `is_inner_bptree_node()`
    pub(crate) fn is_inner(&self) -> bool {
        self.array().is_inner_bptree_node
    }

    /// `set_type(type)`
    pub(crate) fn set_type(&self, r#type: i32) {
        self.change(|array| array.set_type(r#type)) // Throws
    }

    /// `set_context_flag(value)`
    pub(crate) fn set_context_flag(&self, value: bool) {
        self.change(|array| array.set_context_flag(value)) // Throws
    }

    /// As [`Array::destroy`].
    pub(crate) fn destroy(&self) {
        self.change(Array::destroy)
    }

    /// As [`Array::destroy_deep`].
    pub(crate) fn destroy_deep(&self) {
        self.change(Array::destroy_deep)
    }

    /// `write(out, deep = true, only_if_modified)`: writes the node and those below it. Returns the ref that it has
    /// then.
    pub(crate) fn write(&self, out: &dyn ArrayWriter, only_if_modified: bool) -> Result<usize, Error> {
        if only_if_modified && self.is_read_only() {
            return Ok(self.node_ref());
        }
        self.array().view().write(out, only_if_modified)
    }

    /// `write(out, deep = false)`: writes just this node, also if it is in the file already.
    pub(crate) fn write_shallow(&self, out: &dyn ArrayWriter) -> Result<usize, Error> {
        self.with_bytes(|bytes| out.write_array(bytes))
    }

    /// `copy_on_write(min_size)`: if the node is in the file, attaches the array to a copy with room
    /// for that many bytes.
    pub(crate) fn copy_on_write(&self, min_size: usize) {
        self.change(|array| array.node.copy_on_write(min_size)) // Throws
    }

    /// `ensure_size(min_size)`: moves the node to a larger one if it has no room for that many bytes.
    pub(crate) fn ensure_size(&self, min_size: usize) {
        self.change(|array| array.node.ensure_size(min_size)) // Throws
    }

    /// Whether the node moved when the array had no parent, since the last call of this.
    pub(crate) fn take_missing_parent_update(&self) -> bool {
        self.change(|array| array.node.take_missing_parent_update())
    }

    /// `update_parent()`: gives the parent the ref of this array.
    pub(crate) fn update_parent(&self) {
        self.change(Array::update_parent) // Throws
    }
}

/// The child can also be in an element after the last one, for which the node has room. It is there until the node moves or
/// its elements get wider. C++ does this with the tombstones of a table from an old file.
impl ArrayParent for ArrayCell {
    fn child_ref(&self, ndx: usize) -> usize {
        if ndx < self.len() {
            return self.get_ref(ndx);
        }
        self.change(|array| {
            let width = array.width();
            format::get_w(array.payload_mut(), width, ndx) as usize
        })
    }

    fn update_child_ref(&self, ndx: usize, r#ref: usize) {
        self.change(|array| {
            if ndx >= array.len() {
                array.ensure_minimum_width(r#ref as i64); // Throws
                let width = array.width();
                return format::set_w(array.payload_mut(), width, ndx, r#ref as i64); // Throws
            }
            array.set(ndx, r#ref as i64) // Throws
        })
    }
}

/// An array with a parent that is borrowed. Dropping it does nothing to its node.
pub(crate) struct LocalArray<'a>(ArrayCell, PhantomData<&'a ArrayCell>);

impl<'a> LocalArray<'a> {
    /// `Array array(alloc);`
    pub(crate) const fn new(alloc: AllocRef) -> Self {
        LocalArray(ArrayCell::new(alloc), PhantomData)
    }

    /// The array whose ref is element `ndx` of `parent`, which gets the new one if the node moves.
    pub(crate) fn attached(parent: &'a ArrayCell, ndx: usize) -> Self {
        let array = Self::with_parent(parent, ndx);
        array.init_from_parent();
        array
    }

    /// An array with the allocator of `parent`, whose ref is to be at `ndx` in that.
    pub(crate) fn with_parent(parent: &'a ArrayCell, ndx: usize) -> Self {
        assert!(parent.array().has_refs);
        let array = Self::new(parent.allocator());
        // SAFETY: the parent outlives this, and an array of refs has those of nodes in its allocator.
        array.set_parent(unsafe { parent.place(ndx) });
        array
    }
}

impl core::ops::Deref for LocalArray<'_> {
    type Target = ArrayCell;
    fn deref(&self) -> &ArrayCell {
        &self.0
    }
}

// --- Guards ---------------------------------------------------------------------

/// `DeepArrayDestroyGuard`: destroys the node of an array and all below it, unless released.
pub(crate) struct DestroyDeepGuard<'a>(&'a ArrayCell);

impl<'a> DestroyDeepGuard<'a> {
    pub(crate) fn new(array: &'a ArrayCell) -> Self {
        DestroyDeepGuard(array)
    }

    pub(crate) fn release(self) {
        core::mem::forget(self)
    }
}

impl Drop for DestroyDeepGuard<'_> {
    fn drop(&mut self) {
        self.0.destroy_deep()
    }
}

/// A node that no array has yet, as `DeepArrayRefDestroyGuard` holds it.
pub(crate) struct OwnedNode {
    r#ref: NodeRef,
    alloc: AllocRef,
}

impl OwnedNode {
    /// # Safety
    /// `ref` must be that of a node in `alloc` that nothing else uses, nor what is below it.
    pub(crate) unsafe fn new(r#ref: NodeRef, alloc: AllocRef) -> Self {
        OwnedNode { r#ref, alloc }
    }

    /// `parent.add(ref)`: the array then owns the node.
    pub(crate) fn push_to(self, parent: &ArrayCell) {
        parent.push(self.r#ref.get() as i64); // Throws
        self.release();
    }

    /// Something else owns the node now.
    pub(crate) fn release(self) {
        core::mem::forget(self)
    }
}

impl Drop for OwnedNode {
    fn drop(&mut self) {
        // SAFETY: nothing else uses the node.
        unsafe { destroy_deep_ref(self.r#ref, self.alloc) }
    }
}
