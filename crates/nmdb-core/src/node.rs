//! Port of `realm/node.cpp`: what the accessors of all kinds of nodes have in common.
//!
//! Every array in a `.database` file goes through this unit when it is created
//! ([`create_node`]), grows or changes width ([`Node::alloc`]), or is first modified
//! in a write transaction ([`Node::copy_on_write`]). The capacity it picks decides
//! how much space each node takes in the file, so the growth rule (double, cap
//! at `max_array_payload_aligned`, else exact size rounded to 8) and the
//! copy-on-write slack (+64 bytes) are format decisions.
//!
//! The bytes of a new node are not always written before they are read: C++ sets elements that are smaller than a byte
//! by reading and writing the whole byte, and the rest of it can reach the file. The compiler does not see that
//! allocation, so slices of a node are treated as initialized, with unknown content.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ptr::NonNull;
use core::slice;

use crate::abi::layout as L;
use crate::alloc::AllocRef;
use crate::format::{Header, HEADER_SIZE};
use crate::types::{MemRef, NodeRef};

/// `(is_inner_bptree_node, has_refs)` for a `NodeHeader::Type`.
pub(crate) const fn type_flags(r#type: i32) -> (bool, bool) {
    match r#type {
        L::NodeHeader_type_InnerBptreeNode => (true, true),
        L::NodeHeader_type_HasRefs => (false, true),
        _ => (false, false),
    }
}

/// A new node of `byte_size` bytes with this header, in which only the capacity is missing. Also returns the bytes after
/// the header, which are not initialized.
pub(crate) fn new_node<'a>(alloc: AllocRef, mut header: Header, byte_size: usize) -> (MemRef, &'a mut [u8]) {
    header.set_capacity(byte_size);
    let mem = alloc.alloc(byte_size); // Throws
    // SAFETY: the new node has this many bytes, and nothing else refers to it. A header is bytes, so it has no alignment.
    unsafe {
        mem.addr().cast::<Header>().write(header);
        (mem, slice::from_raw_parts_mut(mem.addr().add(HEADER_SIZE), byte_size - HEADER_SIZE))
    }
}

/// `static MemRef Node::create_node(size_t size, Allocator&, bool context_flag,
/// Type, WidthType, int width)`: a node that is not of refs.
pub(crate) fn create_node(alloc: AllocRef, wtype: i32, width: usize, size: usize) -> MemRef {
    let mut header = Header::new(wtype, width);
    header.set_size(size);
    let byte_size = header.byte_size().max(L::Node_initial_capacity);
    new_node(alloc, header, byte_size).0 // Throws
}

/// The new capacity of a node that has `capacity` bytes and needs more: double, but at
/// most the largest array, or else what it needs rounded up to 8.
fn grown_capacity(capacity: usize, needed: usize) -> usize {
    let doubled = capacity.saturating_mul(2).min(L::max_array_payload_aligned);
    if doubled < needed {
        needed.next_multiple_of(8)
    } else {
        doubled
    }
}

// --- Parents ---------------------------------------------------------------

/// What has the refs of other nodes.
pub(crate) trait ArrayParent {
    /// The ref of the child `ndx`.
    fn child_ref(&self, ndx: usize) -> usize;
    /// The child `ndx` is at `ref` now.
    fn update_child_ref(&self, ndx: usize, r#ref: usize);
    /// This, if it is a group.
    #[cfg(not(test))]
    fn as_group(&self) -> Option<&crate::group::Group> {
        None
    }
}

/// Where the ref of a node is, if it has a parent.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    parent: Option<NonNull<dyn ArrayParent>>,
    ndx: usize,
}

impl Place {
    pub(crate) const NONE: Self = Place { parent: None, ndx: 0 };

    /// The child `ndx` of `parent`.
    ///
    /// # Safety
    /// The parent must stay where it is, and valid, for as long as an accessor that has this place is used. Its child
    /// `ndx` must be 0, or the ref of a node of the kind that these accessors are for, in their allocator. It must be so
    /// when they read it, and it can be anything until then.
    pub(crate) unsafe fn new(parent: NonNull<dyn ArrayParent>, ndx: usize) -> Self {
        Place { parent: Some(parent), ndx }
    }

    pub(crate) fn ndx(self) -> usize {
        self.ndx
    }

    /// The parent, if it is a group.
    #[cfg(not(test))]
    fn group(&self) -> Option<&crate::group::Group> {
        self.get()?.as_group()
    }

    fn get(&self) -> Option<&dyn ArrayParent> {
        // SAFETY: the parent is valid.
        self.parent.map(|parent| unsafe { parent.as_ref() })
    }

    /// The ref there. There must be a parent.
    pub(crate) fn child_ref(self) -> usize {
        self.get().expect("the node has a parent").child_ref(self.ndx)
    }

    /// The node whose ref is there, or `None` if there is none.
    pub(crate) fn child(self) -> Option<NodeRef> {
        // SAFETY: this is what `new` asks for.
        unsafe { NodeRef::if_ref(self.child_ref()) }
    }

    /// Whether there was a parent to tell.
    pub(crate) fn update(self, r#ref: usize) -> bool {
        self.get().inspect(|parent| parent.update_child_ref(self.ndx, r#ref)).is_some() // Throws
    }
}

// --- Node -----------------------------------------------------------------

/// The accessor of a node, for the kinds of arrays. They use the header and the bytes, and this the memory.
///
/// If it is attached, the node is one of the allocator, and the header says how many bytes of it are in use.
pub(crate) struct Node {
    alloc: AllocRef,
    /// The header, if this is attached.
    addr: Option<NonNull<Header>>,
    r#ref: usize,
    /// The number of elements.
    len: usize,
    place: Place,
    /// Whether the node moved when there was no parent to tell.
    missing_parent_update: bool,
}

impl Node {
    /// An accessor that is not attached.
    pub(crate) const fn new(alloc: AllocRef) -> Self {
        Node { alloc, addr: None, r#ref: 0, len: 0, place: Place::NONE, missing_parent_update: false }
    }

    pub(crate) fn allocator(&self) -> AllocRef {
        self.alloc
    }

    #[inline]
    pub(crate) fn is_attached(&self) -> bool {
        self.addr.is_some()
    }

    #[inline]
    fn addr(&self) -> NonNull<Header> {
        self.addr.expect("the array is attached")
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.addr();
        self.len
    }

    /// `get_ref()`
    #[inline]
    pub(crate) fn node_ref(&self) -> usize {
        self.addr();
        self.r#ref
    }

    /// `get_mem()`
    pub(crate) fn mem(&self) -> MemRef {
        // SAFETY: the accessor is attached to this node.
        unsafe { MemRef::new(self.addr().as_ptr().cast(), self.r#ref) }
    }

    #[inline]
    pub(crate) fn header(&self) -> &Header {
        // SAFETY: the node starts with its header, and does not change while this is borrowed.
        unsafe { self.addr().as_ref() }
    }

    /// The address of the elements.
    #[inline]
    pub(crate) fn data(&self) -> NonNull<u8> {
        // SAFETY: the node has more than its header.
        unsafe { self.addr().add(1).cast() }
    }

    /// The bytes of the elements, which have this width, and those that make them a multiple of 8.
    #[inline]
    pub(crate) fn payload(&self, width: usize) -> &[u8] {
        let len = self.header().payload_len(self.len, width);
        // SAFETY: the node has these bytes, and does not change while this is borrowed.
        unsafe { slice::from_raw_parts(self.data().as_ptr(), len) }
    }

    /// The header, after [`copy_on_write`](Self::copy_on_write).
    #[inline]
    pub(crate) fn header_mut(&mut self) -> &mut Header {
        self.copy_on_write(0); // Throws
        // SAFETY: the node is not in the file, so nothing else refers to it.
        unsafe { self.addr().as_mut() }
    }

    /// All bytes after the header, after [`copy_on_write`](Self::copy_on_write). Those that no element uses have what was
    /// in the memory before.
    #[inline]
    pub(crate) fn payload_mut(&mut self) -> &mut [u8] {
        let len = self.header_mut().capacity() - HEADER_SIZE; // Throws
        // SAFETY: the node has this capacity and is not in the file, so nothing else refers to it.
        unsafe { slice::from_raw_parts_mut(self.data().as_ptr(), len) }
    }

    /// The number of elements in the accessor. The next change of the node must set that in the header.
    pub(crate) fn set_accessor_len(&mut self, len: usize) {
        self.len = len;
    }

    /// Sets the number of elements, for which the node must have room.
    #[inline]
    pub(crate) fn set_len(&mut self, len: usize) {
        let header = self.header_mut(); // Throws
        assert!(HEADER_SIZE + header.payload_len(len, header.width()) <= header.capacity());
        header.set_size(len);
        self.len = len;
    }

    /// `init_from_mem(mem)`
    #[inline]
    pub(crate) fn attach(&mut self, mem: MemRef) {
        self.addr = NonNull::new(mem.addr().cast());
        self.r#ref = mem.node_ref();
        self.len = self.header().size();
    }

    #[inline]
    pub(crate) fn detach(&mut self) {
        self.addr = None;
    }

    #[inline]
    pub(crate) fn is_read_only(&self) -> bool {
        self.alloc.is_read_only(self.node_ref())
    }

    /// `copy_on_write(min_size)`: if the node is in the file, attaches this to a copy with room for that many bytes.
    #[inline]
    pub(crate) fn copy_on_write(&mut self, min_size: usize) {
        if self.is_read_only() {
            self.do_copy_on_write(min_size); // Throws
        }
    }

    /// `ensure_size(min_size)`: moves the node to a larger one if it has no room for that many bytes.
    pub(crate) fn ensure_size(&mut self, min_size: usize) {
        if self.header().capacity() < min_size {
            self.do_copy_on_write(min_size); // Throws
        }
    }

    /// `void Node::do_copy_on_write(size_t minimum_size)`
    fn do_copy_on_write(&mut self, min_size: usize) {
        let old = self.mem();
        let array_size = HEADER_SIZE + self.header().payload_len(self.len, self.header().width());
        // A bit of slack, so that the next change may not have to reallocate.
        let new_size = array_size.max(min_size).next_multiple_of(8) + 64;

        let mem = self.alloc.alloc(new_size); // Throws
        // SAFETY: the new node is larger than what is copied to it, and starts with a header then.
        unsafe {
            mem.addr().copy_from_nonoverlapping(old.addr(), array_size);
            (*mem.addr().cast::<Header>()).set_capacity(new_size);
        }
        self.moved_to(mem); // Throws
        // SAFETY: neither this nor the parent refers to the old node any more.
        unsafe { self.alloc.free(old) }
    }

    /// The node is at `mem` now, with the same elements.
    fn moved_to(&mut self, mem: MemRef) {
        self.addr = NonNull::new(mem.addr().cast());
        self.r#ref = mem.node_ref();
        self.update_parent(); // Throws
    }

    /// `void Node::alloc(size_t init_size, size_t new_width)`, with room for at least `payload_len` bytes. The caller must
    /// write the elements then.
    pub(crate) fn alloc(&mut self, payload_len: usize, len: usize, width: usize) {
        // REALM_ASSERT_RELEASE(init_size <= max_array_size)
        if len > L::max_array_size {
            std::process::abort();
        }
        assert!(payload_len.next_multiple_of(8) >= self.header().payload_len(len, width));
        let needed = HEADER_SIZE + payload_len;
        self.copy_on_write(needed); // Throws
        let capacity = self.header().capacity();
        if capacity < needed {
            let new_capacity = grown_capacity(capacity, needed);
            // SAFETY: the node has this capacity, and this has the address of the new one before it is used again.
            let mem = unsafe {
                let mem = self.alloc.realloc(self.mem(), capacity, new_capacity); // Throws
                (*mem.addr().cast::<Header>()).set_capacity(new_capacity);
                mem
            };
            self.moved_to(mem); // Throws
        }
        let header = self.header_mut();
        if width != header.width() {
            header.set_width(width);
        }
        header.set_size(len);
        self.len = len;
    }

    /// `destroy()`: frees the node, but none below it. Does nothing if this is not attached.
    pub(crate) fn destroy(&mut self) {
        if self.is_attached() {
            // SAFETY: an accessor owns the node together with the parent, which gets another ref or goes away.
            unsafe { self.alloc.free(self.mem()) }
            self.detach();
        }
    }

    /// The parent, if it is a group.
    #[cfg(not(test))]
    pub(crate) fn parent_group(&self) -> Option<&crate::group::Group> {
        self.place.group()
    }

    /// Where the ref of this node is.
    #[inline]
    pub(crate) fn place(&self) -> Place {
        self.place
    }

    /// `set_parent(parent, ndx_in_parent)`
    #[inline]
    pub(crate) fn set_parent(&mut self, place: Place) {
        self.place = place;
    }

    /// `update_parent()`: gives the parent the ref of this node.
    #[inline]
    pub(crate) fn update_parent(&mut self) {
        if !self.place.update(self.node_ref()) {
            self.missing_parent_update = true;
        }
    }

    /// Whether the node moved when it had no parent, since the last call of this.
    pub(crate) fn take_missing_parent_update(&mut self) -> bool {
        core::mem::take(&mut self.missing_parent_update)
    }
}
