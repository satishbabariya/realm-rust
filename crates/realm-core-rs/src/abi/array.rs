//! Access to C++ `realm::Node` / `realm::Array` objects.
//!
//! C++ owns these objects, so this module is where raw pointers stop:
//! - [`Array`] gives the object's fields names and types;
//! - [`ArrayPtr`] is a handle to one object, with the header-inline members of
//!   `Node` and `Array` as methods;
//! - [`ArrayPtr::elements`], [`ArrayPtr::payload_mut`], [`ArrayPtr::header_ref`]
//!   and [`ArrayPtr::header_mut`] turn the node's memory into slices and
//!   references, so everything that packs or unpacks bits is safe code in
//!   `format.rs`.
//!
//! The inline C++ members have no symbol to call, so they are mirrored line for
//! line, with the release-build behaviour (`REALM_ENABLE_ASSERTIONS 0`:
//! `REALM_ASSERT` compiles to nothing).
//!
//! # Safety contracts
//!
//! The `unsafe` functions here ask for one or more of these:
//!
//! - **Valid array**: the handle points to a constructed `Array` (or a class
//!   that starts with one), aligned to 8 bytes, that stays alive and is not used
//!   by another thread during the call.
//! - **Attached**: a valid array whose `m_data` points just past a node header,
//!   with the header and the payload it describes readable. `init_from_mem`
//!   attaches; `detach` and `destroy` end it.
//! - **Writable**: an attached array whose node is not read-only, so
//!   `copy_on_write` or `alloc` ran since it was attached. The header then holds
//!   the node's real capacity, and nothing else refers to the node.
//! - **Valid allocator**: the pointer is to a live C++ `Allocator`.
//! - **Valid ref**: the ref names a node the given allocator can translate.
//!
//! Memory from a C++ allocator is not always written before it is used: the
//! C++ sets sub-byte elements in fresh nodes by read-modify-write, and the bytes
//! it finds there can reach the file. The compiler cannot see that allocation,
//! so slices over it are treated as initialised with unknown content.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::layout as L;
use crate::alloc::Allocator;
use crate::format::{self, Elements, Header};
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::{offset_of, size_of, MaybeUninit};
use core::ops::Range;
use core::{ptr, slice};
use core::sync::atomic::{AtomicUsize, Ordering};

pub use crate::format::HEADER_SIZE;
use crate::output_stream::{ArrayWriter, OutputStream};
use crate::node::{allocator_alloc, init_header};
pub(crate) use crate::node::node_alloc;
pub use crate::types::MemRef;

/// `realm::Array`, as laid out by the C++ compiler. Never built or moved as a value.
///
/// A reference to one is a promise that it is a valid array (see the contracts in the module
/// docs), with a parent that is null or alive. If it is attached, its node is alive, and
/// attached to nothing else that is used while the array changes. Every way to get a reference
/// from a raw pointer is `unsafe` and carries that obligation, so that the methods are safe.
/// They panic if the array is not attached or an index is out of range.
#[repr(C)]
pub struct Array {
    /// The vptr of `Node` in C++.
    _node_vptr: usize,
    m_data: *mut u8,
    m_ref: usize,
    /// `Allocator& m_alloc`: a reference member is a pointer in the layout.
    m_alloc: *const u8,
    m_size: usize,
    m_parent: *mut u8,
    m_ndx_in_parent: u32,
    m_missing_parent_update: bool,
    /// The base class `ArrayParent`.
    as_parent: ArrayParent,
    _per_width: [usize; 3],
    m_lbound: i64,
    m_ubound: i64,
    m_width: u8,
    m_is_inner_bptree_node: bool,
    m_has_refs: bool,
    m_context_flag: bool,
}

const _: () = {
    assert!(size_of::<Array>() == L::Array_SIZE);
    assert!(offset_of!(Array, m_data) == L::Array_m_data);
    assert!(offset_of!(Array, m_ref) == L::Array_m_ref);
    assert!(offset_of!(Array, m_alloc) == L::Array_m_alloc);
    assert!(offset_of!(Array, m_size) == L::Array_m_size);
    assert!(offset_of!(Array, m_parent) == L::Array_m_parent);
    assert!(offset_of!(Array, m_ndx_in_parent) == L::Array_m_ndx_in_parent);
    assert!(offset_of!(Array, m_missing_parent_update) == L::Array_m_missing_parent_update);
    assert!(offset_of!(Array, as_parent) == L::Array_ARRAYPARENT_BASE);
    assert!(offset_of!(Array, m_lbound) == L::Array_m_lbound);
    assert!(offset_of!(Array, m_ubound) == L::Array_m_ubound);
    assert!(offset_of!(Array, m_width) == L::Array_m_width);
    assert!(offset_of!(Array, m_is_inner_bptree_node) == L::Array_m_is_inner_bptree_node);
    assert!(offset_of!(Array, m_has_refs) == L::Array_m_has_refs);
    assert!(offset_of!(Array, m_context_flag) == L::Array_m_context_flag);
};

/// Pointer to the `realm::Array` subobject of some C++ object.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct ArrayPtr(pub *mut u8);

const _: () = assert!(size_of::<MemRef>() == L::MemRef_SIZE);

/// The virtual functions of an `ArrayParent`, which has the refs of its children. They take the parent.
#[repr(C)]
pub(crate) struct ParentMethods {
    /// Nothing deletes an object through its `ArrayParent`.
    _destructors: [usize; 2],
    get_child_ref: unsafe extern "C-unwind" fn(*const u8, usize) -> usize,
    update_child_ref: unsafe extern "C-unwind" fn(*mut u8, usize, usize),
}
const _: () = {
    assert!(offset_of!(ParentMethods, get_child_ref) == L::ArrayParent_get_child_ref_VSLOT);
    assert!(offset_of!(ParentMethods, update_child_ref) == L::ArrayParent_update_child_ref_VSLOT);
};

impl ParentMethods {
    /// The functions `get_child_ref(ndx)` and `update_child_ref(ndx, ref)`.
    pub(crate) const fn new(
        get_child_ref: unsafe extern "C-unwind" fn(*const u8, usize) -> usize,
        update_child_ref: unsafe extern "C-unwind" fn(*mut u8, usize, usize),
    ) -> Self {
        ParentMethods { _destructors: [0; 2], get_child_ref, update_child_ref }
    }
}

/// An `ArrayParent`.
#[repr(transparent)]
pub(crate) struct ArrayParent(*const ParentMethods);

impl ArrayParent {
    /// A parent with these functions, which get the address of this.
    pub(crate) const fn new(methods: &'static ParentMethods) -> Self {
        ArrayParent(methods)
    }
}

/// An array as the parent of others.
static ARRAY_AS_PARENT: ParentMethods = ParentMethods::new(array_get_child_ref, array_update_child_ref);

/// The ref at `ndx` in the array that `parent` is a part of.
///
/// # Safety
/// `parent` must be the `ArrayParent` of an attached array with more than `ndx` elements.
unsafe extern "C-unwind" fn array_get_child_ref(parent: *const u8, ndx: usize) -> usize {
    // SAFETY: same contract.
    unsafe { ArrayPtr(parent.cast_mut().sub(offset_of!(Array, as_parent))).get_as_ref(ndx) }
}

/// Sets the ref at `ndx`.
///
/// # Safety
/// As for [`array_get_child_ref`]. The parent of the array must be null or alive.
unsafe extern "C-unwind" fn array_update_child_ref(parent: *mut u8, ndx: usize, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { ArrayPtr(parent.sub(offset_of!(Array, as_parent))).set(ndx, r#ref as i64) } // Throws
}

/// The ref of the child `ndx` of an `ArrayParent`.
///
/// # Safety
/// `parent` must be a live `ArrayParent` with this child.
pub(crate) unsafe fn child_ref_in(parent: *const u8, ndx: usize) -> usize {
    // SAFETY: same contract. It starts with its methods.
    unsafe { ((*(*parent.cast::<ArrayParent>()).0).get_child_ref)(parent, ndx) }
}

/// Tells an `ArrayParent` that its child `ndx` is at `ref` now.
///
/// # Safety
/// As for [`child_ref_in`], and it must be writable.
pub(crate) unsafe fn update_child_ref_in(parent: *mut u8, ndx: usize, r#ref: usize) {
    // SAFETY: same contract. It starts with its methods.
    unsafe { ((*(*parent.cast::<ArrayParent>()).0).update_child_ref)(parent, ndx, r#ref) } // Throws
}

/// The function in vtable slot `slot` (a byte offset from the address point) of
/// the C++ object at `obj`.
///
/// # Safety
/// `obj` must point to a live C++ object with a vptr at offset 0 and a function
/// in that slot. `F` must be the function pointer type of that function.
#[inline]
pub(crate) unsafe fn vtable_fn<F: Copy>(obj: *const u8, slot: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<*const u8>()) };
    // SAFETY: the caller guarantees the vptr and the slot, and that the slot
    // holds an `F`, which is pointer-sized as checked above.
    unsafe {
        let vptr = *obj.cast::<*const u8>();
        *vptr.add(slot).cast::<F>()
    }
}

/// The header at the start of a node.
///
/// # Safety
/// `header` must point to a node header that stays readable and unmodified for
/// `'a`.
#[inline]
pub(crate) unsafe fn header_at<'a>(header: *const u8) -> &'a Header {
    // SAFETY: `Header` is a transparent `[u8; 8]` with alignment 1; the caller
    // guarantees the 8 bytes.
    unsafe { &*header.cast::<Header>() }
}

/// `NodeHeader::get_hasrefs_from_header`
///
/// # Safety
/// `header` must point to a readable node header.
#[inline]
pub unsafe fn get_hasrefs_from_header(header: *const u8) -> bool {
    // SAFETY: same contract; the reference does not outlive this call.
    unsafe { header_at(header) }.has_refs()
}

/// `NodeHeader::get_size_from_header`
///
/// # Safety
/// `header` must point to a readable node header.
#[inline]
pub unsafe fn get_size_from_header(header: *const u8) -> usize {
    // SAFETY: same contract; the reference does not outlive this call.
    unsafe { header_at(header) }.size()
}

/// `NodeHeader::get_data_from_header`
///
/// # Safety
/// `header` must point to a node header.
#[inline]
pub unsafe fn get_data_from_header(header: *mut u8) -> *mut u8 {
    // SAFETY: the payload follows the header in the same allocation.
    unsafe { header.add(HEADER_SIZE) }
}

/// Element `ndx`, of `W` bits, of the payload at `data`. Forms a slice over just
/// the bytes that hold the element, so it needs no array size.
///
/// # Safety
/// The bytes holding element `ndx` must be readable.
#[inline(always)]
pub(crate) unsafe fn read_element<const W: usize>(data: *const u8, ndx: usize) -> i64 {
    let at = format::locate::<W>(ndx);
    // SAFETY: `at` covers exactly the bytes that hold the element.
    let bytes = unsafe { core::slice::from_raw_parts(data.add(at.offset), at.len) };
    format::get::<W>(bytes, at.index)
}

/// `Allocator::is_read_only(ref)`: `ref < m_baseline.load(relaxed)`.
///
/// # Safety
/// `alloc` must be a valid allocator.
#[inline]
pub(crate) unsafe fn alloc_is_read_only(alloc: *const u8, r#ref: usize) -> bool {
    // SAFETY: `m_baseline` is a `std::atomic<size_t>` at this offset of a live
    // `Allocator`, and `AtomicUsize` has the same representation.
    let baseline = unsafe { &*alloc.add(L::Allocator_m_baseline).cast::<AtomicUsize>() };
    r#ref < baseline.load(Ordering::Relaxed)
}

/// `void Allocator::free_(ref_type, const char*) noexcept` (inline)
///
/// # Safety
/// `alloc` must be a valid allocator, and `ref` a node it allocated at `addr`
/// that nothing uses after this call.
#[inline]
pub unsafe fn allocator_free(alloc: *const u8, r#ref: usize, addr: *mut u8) {
    // SAFETY: same contract.
    unsafe { Allocator::do_free(alloc.cast(), r#ref, addr) }
}

/// `char* Allocator::translate(ref_type) const noexcept`
///
/// # Safety
/// `alloc` must be a valid allocator and `ref` a valid ref in it.
#[inline]
pub unsafe fn translate(alloc: *const u8, r#ref: usize) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { crate::alloc::translate(alloc, r#ref) }
}

/// `static void Node::destroy(ref_type, Allocator&) noexcept` (inline):
/// `alloc.free_(MemRef(ref, alloc))`.
///
/// # Safety
/// `alloc` must be a valid allocator and `ref` a valid ref in it that nothing
/// uses after this call.
#[inline]
pub unsafe fn destroy_ref(r#ref: usize, alloc: *const u8) {
    // SAFETY: same contract; `translate` returns the node's own address.
    unsafe { allocator_free(alloc, r#ref, translate(alloc, r#ref)) }
}

/// `static void Array::destroy_deep(ref_type, Allocator&) noexcept` (inline).
///
/// # Safety
/// `alloc` must be a valid allocator and `ref` a valid ref in it. Nothing may use
/// that node, or any node below it, after this call.
#[inline]
pub unsafe fn destroy_deep_ref(r#ref: usize, alloc: *const u8) {
    // SAFETY: the caller guarantees the ref, so `addr` is its node. The local
    // array stays in place while its handle is used.
    unsafe {
        let addr = translate(alloc, r#ref);
        if !get_hasrefs_from_header(addr) {
            allocator_free(alloc, r#ref, addr);
            return;
        }
        let mut array = stack_array(alloc);
        let a = array.ptr();
        a.init_from_mem(MemRef { addr, r#ref });
        a.destroy_deep();
    }
}

/// `Array a(alloc);` on the Rust stack.
///
/// # Safety
/// `alloc` must be a valid allocator for as long as the array is used.
#[inline]
pub unsafe fn stack_array(alloc: *const u8) -> StackArray {
    // SAFETY: same contract.
    unsafe { StackArray::new(alloc) }
}

/// `static MemRef Array::create(Type, bool, WidthType, size_t, int_fast64_t, Allocator&)`
///
/// # Safety
/// `alloc` must be a valid allocator.
#[inline]
pub unsafe fn create_static(
    r#type: i32,
    context_flag: bool,
    wtype: i32,
    size: usize,
    value: i64,
    alloc: *const u8,
) -> MemRef {
    // SAFETY: same contract.
    unsafe { crate::array::create(r#type, context_flag as u32, wtype, size, value, alloc) }
}

impl Array {
    /// `Array(alloc)`: not attached.
    ///
    /// # Safety
    /// `this` must be writable, and `alloc` a valid allocator that outlives the array.
    pub(crate) unsafe fn construct(this: *mut Self, alloc: *const u8) {
        // SAFETY: same contract.
        unsafe { construct_array_at(this.cast(), alloc) }
    }

    /// The handle for the `unsafe` operations. It must not be used to change the array.
    #[inline]
    pub(crate) fn as_ptr(&self) -> ArrayPtr {
        ArrayPtr((&raw const *self).cast_mut().cast())
    }

    /// The handle for the `unsafe` operations.
    #[inline]
    pub(crate) fn as_mut_ptr(&mut self) -> ArrayPtr {
        ArrayPtr((&raw mut *self).cast())
    }

    /// `m_alloc`.
    pub(crate) fn allocator(&self) -> *const u8 {
        self.m_alloc
    }

    #[inline]
    pub(crate) fn is_attached(&self) -> bool {
        !self.m_data.is_null()
    }

    /// `m_size`. The array must be attached.
    #[inline]
    pub(crate) fn len(&self) -> usize {
        assert!(self.is_attached());
        self.m_size
    }

    #[inline]
    pub(crate) fn elements(&self) -> Elements<'_> {
        assert!(self.is_attached());
        // SAFETY: the array is attached, and not changed while it is borrowed.
        unsafe { self.as_ptr().elements() }
    }

    #[inline]
    pub(crate) fn get(&self, ndx: usize) -> i64 {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { self.as_ptr().get(ndx) }
    }

    /// `get_as_ref`.
    #[inline]
    pub(crate) fn get_ref(&self, ndx: usize) -> usize {
        self.get(ndx) as usize
    }

    /// `set`. In an array of refs, `value` must be 0, a tagged integer or a valid ref.
    #[inline]
    pub(crate) fn set(&mut self, ndx: usize, value: i64) {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { self.as_mut_ptr().set(ndx, value) } // Throws
    }

    /// `insert`. The value is as for [`Self::set`].
    #[inline]
    pub(crate) fn insert(&mut self, ndx: usize, value: i64) {
        assert!(ndx <= self.len());
        // SAFETY: the array is attached, and `ndx` is not past its end.
        unsafe { self.as_mut_ptr().insert(ndx, value) } // Throws
    }

    /// `erase`.
    #[inline]
    pub(crate) fn remove(&mut self, ndx: usize) {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { self.as_mut_ptr().erase(ndx) } // Throws
    }

    #[inline]
    pub(crate) fn detach(&mut self) {
        self.m_data = ptr::null_mut();
    }

    /// `Array(alloc)`: not attached.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the array.
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        let mut array = MaybeUninit::uninit();
        // SAFETY: same contract. The array has no pointers to itself.
        unsafe {
            Self::construct(array.as_mut_ptr(), alloc);
            array.assume_init()
        }
    }

    /// `Array(alloc)` with the allocator of this one.
    pub(crate) fn sibling(&self) -> Self {
        // SAFETY: the allocator of a valid array is valid. All arrays of an allocator go before it.
        unsafe { Self::new(self.m_alloc) }
    }

    /// `m_width`
    pub(crate) fn width(&self) -> usize {
        assert!(self.is_attached());
        usize::from(self.m_width)
    }

    /// The least and the greatest integer that an element can have at this width.
    pub(crate) fn bounds(&self) -> (i64, i64) {
        assert!(self.is_attached());
        (self.m_lbound, self.m_ubound)
    }

    /// `get_ref()`
    pub(crate) fn node_ref(&self) -> usize {
        assert!(self.is_attached());
        self.m_ref
    }

    pub(crate) fn context_flag(&self) -> bool {
        assert!(self.is_attached());
        self.m_context_flag
    }

    /// `add(value)`. The value is as for [`Self::set`].
    pub(crate) fn push(&mut self, value: i64) {
        self.insert(self.len(), value) // Throws
    }

    /// `erase(begin, end)`
    pub(crate) fn remove_range(&mut self, range: Range<usize>) {
        assert!(range.start <= range.end && range.end <= self.len());
        // SAFETY: the array is attached and has these elements.
        unsafe { self.as_mut_ptr().erase_range(range.start, range.end) } // Throws
    }

    /// `truncate(len)`: nothing below the array is freed.
    pub(crate) fn truncate(&mut self, len: usize) {
        assert!(len <= self.len());
        // SAFETY: the array is attached and has this many elements.
        unsafe { self.as_mut_ptr().truncate(len) } // Throws
    }

    /// `truncate_and_destroy_children(len)`
    pub(crate) fn truncate_deep(&mut self, len: usize) {
        assert!(len <= self.len());
        // SAFETY: the array is attached and has this many elements. What is below it is its own.
        unsafe { self.as_mut_ptr().truncate_and_destroy_children(len) } // Throws
    }

    /// `move(dst, ndx)`: moves the elements from `ndx` to the end of `dst`.
    pub(crate) fn move_to(&mut self, dst: &mut Array, ndx: usize) {
        assert!(ndx <= self.len() && dst.is_attached());
        // SAFETY: the arrays are attached, and this has the elements.
        unsafe { crate::array::move_to(self.as_mut_ptr().0, dst.as_mut_ptr().0, ndx) } // Throws
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: i64, range: Range<usize>) -> Option<usize> {
        self.elements().find_first(value, range)
    }

    /// The bytes of the elements, and those that make them a multiple of 8.
    pub(crate) fn payload(&self) -> &[u8] {
        assert!(self.is_attached());
        // SAFETY: the array is attached, and not changed while it is borrowed. Its node has these bytes.
        unsafe {
            let len = self.as_ptr().header_ref().payload_len(self.m_size, self.m_width.into());
            slice::from_raw_parts(self.m_data, len)
        }
    }

    pub(crate) fn is_read_only(&self) -> bool {
        assert!(self.is_attached());
        // SAFETY: a valid array has a valid allocator.
        unsafe { self.as_ptr().is_read_only() }
    }

    /// `copy_on_write()`
    pub(crate) fn copy_on_write(&mut self) {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { self.as_mut_ptr().copy_on_write() } // Throws
    }

    /// All bytes of the node, after [`copy_on_write`](Self::copy_on_write). Those that no element uses have what was in the
    /// memory before.
    pub(crate) fn payload_mut(&mut self) -> &mut [u8] {
        self.copy_on_write(); // Throws
        // SAFETY: the array is attached and writable.
        unsafe { self.as_mut_ptr().payload_mut() }
    }

    /// `alloc(len, width)`: the array gets this length and width. The caller must write the elements then.
    pub(crate) fn alloc(&mut self, len: usize, width: usize) {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { self.as_mut_ptr().alloc(len, width) } // Throws
    }

    /// As [`alloc`](Self::alloc), with room for at least `payload_len` bytes, which must be enough for the elements.
    pub(crate) fn alloc_payload(&mut self, payload_len: usize, len: usize, width: usize) {
        assert!(self.is_attached());
        // SAFETY: the array is attached. The assertion is for what the caller says.
        unsafe {
            assert!(payload_len.next_multiple_of(8) >= self.as_ptr().header_ref().payload_len(len, width));
            self.as_mut_ptr().alloc_payload(payload_len, len, width); // Throws
        }
    }

    /// Sets the length, which must not need more bytes than the node has, after [`copy_on_write`](Self::copy_on_write).
    pub(crate) fn set_len(&mut self, len: usize) {
        self.copy_on_write(); // Throws
        // SAFETY: the array is attached and writable.
        unsafe {
            let array = self.as_mut_ptr();
            let header = array.header_mut();
            assert!(HEADER_SIZE + header.payload_len(len, header.width()) <= header.capacity());
            header.set_size(len);
            array.set_size_field(len);
        }
    }

    /// `set_context_flag(value)`
    pub(crate) fn set_context_flag(&mut self, value: bool) {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { self.as_mut_ptr().set_context_flag(value) } // Throws
    }

    /// `create(type, context_flag, length, value)`: attaches the array to a new node.
    pub(crate) fn create(&mut self, r#type: i32, context_flag: bool, length: usize, value: i64) {
        // SAFETY: the array is valid.
        unsafe { self.as_mut_ptr().create_sized(r#type, context_flag, length, value) } // Throws
    }

    /// Attaches the array to a new node without elements, whose width counts what `wtype` says.
    pub(crate) fn create_empty(&mut self, wtype: i32) {
        // SAFETY: a valid array has a valid allocator. The node is new.
        unsafe {
            let mem = create_static(L::NodeHeader_type_Normal, false, wtype, 0, 0, self.m_alloc); // Throws
            self.as_mut_ptr().init_from_mem(mem);
        }
    }

    /// Attaches the array to a new node for elements of `width` bytes.
    pub(crate) fn create_wide(&mut self, width: usize) {
        const CAPACITY: usize = L::Node_initial_capacity;
        let wtype = L::NodeHeader_wtype_Multiply;
        // SAFETY: a valid array has a valid allocator. The new node has room for its header.
        unsafe {
            let mem = allocator_alloc(self.m_alloc, CAPACITY); // Throws
            init_header(mem.addr, false, false, false, wtype, width as i32, 0, CAPACITY);
            self.init_from_mem(mem);
        }
    }

    /// `init_from_ref(ref)`
    ///
    /// # Safety
    /// `ref` must be that of a node in the allocator of the array.
    pub(crate) unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.as_mut_ptr().init_from_ref(r#ref) }
    }

    /// `init_from_mem(mem)`
    ///
    /// # Safety
    /// `mem` must be a node in the allocator of the array.
    pub(crate) unsafe fn init_from_mem(&mut self, mem: MemRef) {
        // SAFETY: same contract.
        unsafe { self.as_mut_ptr().init_from_mem(mem) }
    }

    /// The parent, which can be null, and the index in it.
    pub(crate) fn parent(&self) -> (*mut u8, usize) {
        (self.m_parent, self.m_ndx_in_parent as usize)
    }

    /// `set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// `parent` must be null, or an `ArrayParent` that outlives the use of it by the array, with the ref of the array at
    /// `ndx_in_parent`.
    pub(crate) unsafe fn set_parent(&mut self, (parent, ndx_in_parent): (*mut u8, usize)) {
        // SAFETY: same contract.
        unsafe { self.as_mut_ptr().set_parent(parent, ndx_in_parent) }
    }

    /// `static_cast<ArrayParent*>(&array)`
    pub(crate) fn as_parent(&mut self) -> *mut u8 {
        // SAFETY: the array is valid.
        unsafe { self.as_mut_ptr().as_array_parent() }
    }

    /// `update_parent()`: gives the parent the ref of this array.
    pub(crate) fn update_parent(&mut self) {
        assert!(self.is_attached());
        // SAFETY: the parent of a valid array is null or alive.
        unsafe { self.as_mut_ptr().update_parent() } // Throws
    }

    /// `destroy()`: frees the node, but none below it. Does nothing if the array is not attached.
    pub(crate) fn destroy(&mut self) {
        // SAFETY: nothing else uses the node, and this does not either any more.
        unsafe { self.as_mut_ptr().destroy() }
    }

    /// `destroy_deep()`: frees the node and those below it. Does nothing if the array is not attached.
    pub(crate) fn destroy_deep(&mut self) {
        // SAFETY: as in `destroy`, also for the nodes below.
        unsafe { self.as_mut_ptr().destroy_deep() }
    }

    /// The node whose ref the element is. The caller must replace the element or remove it.
    pub(crate) fn disown(&mut self, ndx: usize) -> Option<OwnedNode> {
        assert!(self.m_has_refs);
        // SAFETY: an array of refs owns what they refer to.
        as_ref(self.get(ndx)).map(|r#ref| unsafe { OwnedNode::new(r#ref, self.m_alloc) })
    }

    /// The node whose ref the element is, or `None` if it is 0 or a tagged integer.
    pub(crate) fn child(&self, ndx: usize) -> Option<NodeView<'_>> {
        assert!(self.m_has_refs);
        // SAFETY: an array of refs owns what they refer to, and does not change while it is borrowed.
        as_ref(self.get(ndx)).map(|r#ref| unsafe { NodeView::new(r#ref, self.m_alloc) })
    }
}

/// The ref that an element of an array of refs is.
fn as_ref(value: i64) -> Option<usize> {
    (value != 0 && value & 1 == 0).then_some(value as usize)
}

/// A node that nothing changes during `'a`.
#[derive(Clone, Copy)]
pub(crate) struct NodeView<'a> {
    pub(crate) header: &'a Header,
    pub(crate) payload: &'a [u8],
    alloc: *const u8,
}

impl<'a> NodeView<'a> {
    /// # Safety
    /// `ref` must be that of a node in `alloc`, which is valid. Nothing changes the node, or one below it, during `'a`.
    pub(crate) unsafe fn new(r#ref: usize, alloc: *const u8) -> Self {
        // SAFETY: same contract. The payload follows the header.
        unsafe {
            let addr = translate(alloc, r#ref);
            let header = header_at(addr);
            let len = header.byte_size() - HEADER_SIZE;
            NodeView { header, payload: slice::from_raw_parts(addr.add(HEADER_SIZE), len), alloc }
        }
    }

    pub(crate) fn allocator(self) -> *const u8 {
        self.alloc
    }

    pub(crate) fn elements(self) -> Elements<'a> {
        Elements::new(self.payload, self.header.width(), self.header.size())
    }

    /// As [`Array::child`].
    pub(crate) fn child(self, ndx: usize) -> Option<NodeView<'a>> {
        assert!(self.header.has_refs() && ndx < self.header.size());
        // SAFETY: a node of refs owns what they refer to.
        as_ref(self.elements().get(ndx)).map(|r#ref| unsafe { NodeView::new(r#ref, self.alloc) })
    }
}

/// An [`Array`] in a C++ object that other pointers reach while a shared reference to it exists.
/// It makes the promises of [`Array`]. No method returns a reference into the array, so it can
/// change between any two calls.
#[repr(transparent)]
pub struct ArrayCell(UnsafeCell<Array>);

impl ArrayCell {
    /// An accessor that is not attached.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the accessor.
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        ArrayCell(UnsafeCell::new(unsafe { Array::new(alloc) }))
    }

    /// The handle for the `unsafe` operations.
    #[inline]
    pub(crate) fn as_ptr(&self) -> ArrayPtr {
        ArrayPtr(self.0.get().cast())
    }

    /// `static_cast<ArrayParent*>(&array)`, to be the parent of another array.
    pub(crate) fn as_array_parent(&self) -> *mut u8 {
        // SAFETY: the array is valid.
        unsafe { self.as_ptr().as_array_parent() }
    }

    #[inline]
    fn array(&self) -> &Array {
        // SAFETY: the array is valid. The callers do nothing that changes it while they use this.
        unsafe { &*self.0.get() }
    }

    /// Runs `change`, which must only use this array through its argument. An array is not its own
    /// ancestor, so telling its parent of a change does not come back to it.
    #[inline]
    fn change(&self, change: impl FnOnce(&mut Array)) {
        // SAFETY: the array is valid, and used in no other way until `change` returns.
        change(unsafe { &mut *self.0.get() })
    }

    /// `m_alloc`.
    pub(crate) fn allocator(&self) -> *const u8 {
        self.array().allocator()
    }

    #[inline]
    pub(crate) fn is_attached(&self) -> bool {
        self.array().is_attached()
    }

    /// `get_parent()`, which can be null.
    pub(crate) fn parent(&self) -> *mut u8 {
        self.array().m_parent
    }

    /// `get_ndx_in_parent()`.
    pub(crate) fn ndx_in_parent(&self) -> usize {
        self.array().m_ndx_in_parent as usize
    }

    /// `m_size`. The array must be attached.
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

    #[inline]
    pub(crate) fn detach(&self) {
        self.change(Array::detach)
    }

    /// `get_ref()`: the ref of the node. The array must be attached.
    pub(crate) fn node_ref(&self) -> usize {
        assert!(self.is_attached());
        self.array().m_ref
    }

    /// `find_first(value, begin)`
    pub(crate) fn find_first(&self, value: i64, begin: usize) -> Option<usize> {
        assert!(begin <= self.len());
        // SAFETY: the array is attached.
        let ndx = unsafe { self.as_ptr().find_first(value, begin, usize::MAX) };
        (ndx != usize::MAX).then_some(ndx)
    }

    /// `create(type, context_flag, length, value)`: attaches the array to a new node.
    pub(crate) fn create(&self, r#type: i32, context_flag: bool, length: usize, value: i64) {
        // SAFETY: the array is valid.
        unsafe { self.as_ptr().create_sized(r#type, context_flag, length, value) } // Throws
    }

    /// `init_from_mem(mem)`
    ///
    /// # Safety
    /// `mem` must be a node in the allocator of the array.
    pub(crate) unsafe fn init_from_mem(&self, mem: MemRef) {
        // SAFETY: same contract.
        unsafe { self.as_ptr().init_from_mem(mem) }
    }

    /// `init_from_ref(ref)`
    ///
    /// # Safety
    /// `ref` must be that of a node in the allocator of the array.
    pub(crate) unsafe fn init_from_ref(&self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.as_ptr().init_from_ref(r#ref) }
    }

    /// `get_byte_size()`: the size of the node with its header. The array must be attached.
    pub(crate) fn byte_size(&self) -> usize {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { crate::array::get_byte_size(self.as_ptr().0) }
    }

    /// `ensure_minimum_width(value)`: makes the elements wide enough for `value`.
    pub(crate) fn ensure_minimum_width(&self, value: i64) {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { crate::array::ensure_minimum_width(self.as_ptr().0, value) } // Throws
    }

    /// `upper_bound_int(value)`: the index of the first element that is greater, in a sorted array.
    pub(crate) fn upper_bound(&self, value: i64) -> usize {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { crate::array::upper_bound_int(self.as_ptr().0, value) }
    }

    /// `lower_bound_int(value)`: the index of the first element that is not less, in a sorted array.
    pub(crate) fn lower_bound(&self, value: i64) -> usize {
        self.array().elements().partition_point(|element| element < value)
    }

    /// `is_inner_bptree_node()`
    pub(crate) fn is_inner(&self) -> bool {
        assert!(self.is_attached());
        self.array().m_is_inner_bptree_node
    }

    /// `set_type(type)`
    pub(crate) fn set_type(&self, r#type: i32) {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { crate::array::set_type(self.as_ptr().0, r#type) } // Throws
    }

    /// `set_context_flag(value)`
    pub(crate) fn set_context_flag(&self, value: bool) {
        self.change(|array| array.set_context_flag(value)) // Throws
    }

    /// As [`Array::truncate_deep`].
    pub(crate) fn truncate_deep(&self, len: usize) {
        self.change(|array| array.truncate_deep(len)) // Throws
    }

    /// As [`Array::destroy_deep`].
    pub(crate) fn destroy_deep(&self) {
        self.change(Array::destroy_deep)
    }

    /// `Array(alloc)` with the allocator of this one.
    pub(crate) fn sibling(&self) -> LocalArray<'static> {
        LocalArray(ArrayCell(UnsafeCell::new(self.array().sibling())), PhantomData)
    }

    /// `write(out, deep, only_if_modified = true)`: writes the node, and with `deep` also those below
    /// it, if they are not in the file already. Returns the ref that it has then.
    ///
    /// # Safety
    /// The array must be attached to a valid tree of nodes.
    pub(crate) unsafe fn write_modified(&self, out: &dyn ArrayWriter, deep: bool) -> usize {
        // SAFETY: same contract.
        unsafe {
            let array = self.as_ptr();
            if array.is_read_only() {
                array.r#ref()
            } else if deep && array.has_refs() {
                crate::array::do_write_deep(array.0, out, true) // Throws
            } else {
                crate::array::do_write_shallow(array.0, out) // Throws
            }
        }
    }

    /// `write(out, deep, only_if_modified = false)`: writes the node, and with `deep` also those below it.
    /// Returns the ref that it has in the stream.
    ///
    /// # Safety
    /// The array must be attached to a node, and with `deep` to a valid tree of nodes.
    pub(crate) unsafe fn write_all(&self, out: &OutputStream, deep: bool) -> usize {
        // SAFETY: same contract.
        unsafe {
            let array = self.as_ptr();
            if deep && array.has_refs() {
                crate::array::do_write_deep(array.0, out, false) // Throws
            } else {
                crate::array::do_write_shallow(array.0, out) // Throws
            }
        }
    }

    /// `sum()`. The array must be attached.
    pub(crate) fn sum(&self) -> i64 {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { crate::array::sum(self.as_ptr().0, 0, usize::MAX) }
    }

    /// `set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// `parent` must be null, or an `ArrayParent` that outlives the use of it by the array, with
    /// the ref of the array at `ndx_in_parent`.
    pub(crate) unsafe fn set_parent(&self, parent: *mut u8, ndx_in_parent: usize) {
        // SAFETY: same contract.
        unsafe { self.as_ptr().set_parent(parent, ndx_in_parent) }
    }

    /// `destroy()`: frees the node, but none below it.
    ///
    /// # Safety
    /// Nothing may use the node after this.
    pub(crate) unsafe fn destroy(&self) {
        // SAFETY: same contract.
        unsafe { self.as_ptr().destroy() }
    }

    /// `truncate(len)`
    pub(crate) fn truncate(&self, len: usize) {
        assert!(self.is_attached() && len <= self.len());
        // SAFETY: the array is attached and has this many elements.
        unsafe { self.as_ptr().truncate(len) } // Throws
    }

    /// `get_mem()`: where the node is. The array must be attached.
    pub(crate) fn mem(&self) -> MemRef {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { self.as_ptr().get_mem() }
    }

    /// `copy_on_write(min_size)`: if the node is in the file, attaches the array to a copy with room
    /// for that many bytes. The array must be attached.
    pub(crate) fn copy_on_write(&self, min_size: usize) {
        assert!(self.is_attached());
        // SAFETY: the array is attached, and to a node that nothing else uses.
        unsafe {
            if self.as_ptr().is_read_only() {
                crate::node::node_do_copy_on_write(self.as_ptr().0, min_size); // Throws
            }
        }
    }

    /// `ensure_size(min_size)`: moves the node to a larger one if it has no room for that many bytes.
    pub(crate) fn ensure_size(&self, min_size: usize) {
        assert!(self.is_attached());
        // SAFETY: as in `copy_on_write`.
        unsafe {
            if crate::node::get_capacity_from_header(self.as_ptr().header()) < min_size {
                crate::node::node_do_copy_on_write(self.as_ptr().0, min_size); // Throws
            }
        }
    }

    /// `clear_missing_parent_update()`
    pub(crate) fn clear_missing_parent_update(&self) {
        self.change(|array| array.m_missing_parent_update = false)
    }

    /// `update_parent()`: gives the parent the ref of this array, which must be attached.
    pub(crate) fn update_parent(&self) {
        assert!(self.is_attached());
        // SAFETY: the parent of a valid array is null or alive.
        unsafe { self.as_ptr().update_parent() } // Throws
    }
}

/// An `Array` on the stack, with a parent that stays in place during `'a`. Its destructor does
/// nothing, also not to its node.
pub(crate) struct LocalArray<'a>(ArrayCell, PhantomData<&'a ArrayCell>);

impl<'a> LocalArray<'a> {
    /// `Array array(alloc);`
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the array.
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        let mut array = MaybeUninit::uninit();
        // SAFETY: same contract. The array has no pointers to itself.
        unsafe {
            Array::construct(array.as_mut_ptr(), alloc);
            LocalArray(ArrayCell(UnsafeCell::new(array.assume_init())), PhantomData)
        }
    }

    /// The array whose ref is element `ndx` of `parent`, which gets the new one if the node moves.
    pub(crate) fn attached(parent: &'a ArrayCell, ndx: usize) -> Self {
        assert!(parent.array().m_has_refs);
        let r#ref = as_ref(parent.get(ndx)).expect("the element is the ref of a node");
        let array = Self::with_parent(parent, ndx);
        // SAFETY: an array of refs has those of nodes in its allocator.
        unsafe { array.init_from_ref(r#ref) }
        array
    }

    /// An array with the allocator of `parent`, whose ref is to be at `ndx` in that.
    pub(crate) fn with_parent(parent: &'a ArrayCell, ndx: usize) -> Self {
        // SAFETY: the allocator of a valid array is valid. The parent outlives this.
        unsafe {
            let array = Self::new(parent.allocator());
            array.as_ptr().set_parent(parent.as_array_parent(), ndx);
            array
        }
    }
}

impl core::ops::Deref for LocalArray<'_> {
    type Target = ArrayCell;
    fn deref(&self) -> &ArrayCell {
        &self.0
    }
}

/// `DeepArrayDestroyGuard`: destroys the node of an array and all below it, unless released.
pub(crate) struct DestroyDeepGuard<'a>(&'a ArrayCell);

impl<'a> DestroyDeepGuard<'a> {
    /// # Safety
    /// If the guard is not released, nothing uses the node after it is dropped.
    pub(crate) unsafe fn new(array: &'a ArrayCell) -> Self {
        DestroyDeepGuard(array)
    }

    pub(crate) fn release(self) {
        core::mem::forget(self)
    }
}

impl Drop for DestroyDeepGuard<'_> {
    fn drop(&mut self) {
        if self.0.is_attached() {
            // SAFETY: the array is attached, and its node is not used again.
            unsafe { self.0.as_ptr().destroy_deep() }
        }
    }
}

/// A node that no array has yet, as `DeepArrayRefDestroyGuard` holds it.
pub(crate) struct OwnedNode {
    r#ref: usize,
    alloc: *const u8,
}

impl OwnedNode {
    /// # Safety
    /// `ref` must be that of a new node in `alloc`, and all below it.
    pub(crate) unsafe fn new(r#ref: usize, alloc: *const u8) -> Self {
        OwnedNode { r#ref, alloc }
    }

    /// `parent.add(ref)`: the array then owns the node.
    pub(crate) fn push_to(self, parent: &ArrayCell) {
        parent.push(self.r#ref as i64); // Throws
        self.release();
    }

    /// Something else owns the node now.
    pub(crate) fn release(self) {
        core::mem::forget(self)
    }
}

impl Drop for OwnedNode {
    fn drop(&mut self) {
        // SAFETY: the node is owned.
        unsafe { destroy_deep_ref(self.r#ref, self.alloc) }
    }
}

// Fields. Each accessor goes through the raw place, never through a reference to
// the whole object: C++ holds pointers to it, and its constructor leaves some
// fields unset until the array is attached.
impl ArrayPtr {
    #[inline]
    fn repr(self) -> *mut Array {
        self.0.cast()
    }

    /// `m_data`: the payload, or null when detached.
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn data(self) -> *mut u8 {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_data }
    }
    /// # Safety
    /// Needs a valid array. A non-null `v` must point just past a node header.
    #[inline]
    pub unsafe fn set_data_field(self, v: *mut u8) {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_data = v }
    }
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn r#ref(self) -> usize {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_ref }
    }
    /// Points the array to the node at `mem`: `m_ref` and `m_data`.
    ///
    /// # Safety
    /// Needs a valid array, and a node of its allocator.
    #[inline]
    pub(crate) unsafe fn set_mem(self, mem: MemRef) {
        // SAFETY: same contract. The payload follows the header.
        unsafe {
            (*self.repr()).m_ref = mem.r#ref;
            (*self.repr()).m_data = mem.addr.add(HEADER_SIZE);
        }
    }
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn alloc_ptr(self) -> *const u8 {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_alloc }
    }
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn size(self) -> usize {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_size }
    }
    /// # Safety
    /// Needs a valid array. If it is attached, the node must hold `v` elements.
    #[inline]
    pub unsafe fn set_size_field(self, v: usize) {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_size = v }
    }
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn width(self) -> u8 {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_width }
    }
    /// The smallest and largest value the current width can hold.
    ///
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub(crate) unsafe fn bounds(self) -> (i64, i64) {
        // SAFETY: attaching set both fields.
        unsafe { ((*self.repr()).m_lbound, (*self.repr()).m_ubound) }
    }
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub(crate) unsafe fn is_inner_bptree_node(self) -> bool {
        // SAFETY: attaching set this field.
        unsafe { (*self.repr()).m_is_inner_bptree_node }
    }
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub unsafe fn has_refs(self) -> bool {
        // SAFETY: attaching set this field.
        unsafe { (*self.repr()).m_has_refs }
    }
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub unsafe fn context_flag_field(self) -> bool {
        // SAFETY: attaching set this field.
        unsafe { (*self.repr()).m_context_flag }
    }
    /// `Node::get_parent()`
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn parent(self) -> *mut u8 {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_parent }
    }
    /// `Node::get_ndx_in_parent()`
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn ndx_in_parent(self) -> usize {
        // SAFETY: a valid array has this field.
        unsafe { (*self.repr()).m_ndx_in_parent as usize }
    }
    /// `Node::set_parent(ArrayParent*, size_t)` — note the parent is an
    /// `ArrayParent*`, i.e. already adjusted to that subobject.
    ///
    /// # Safety
    /// Needs a valid array. `parent` must be null or outlive the array's use of
    /// it, and hold this array's ref at `ndx_in_parent`.
    #[inline]
    pub unsafe fn set_parent(self, parent: *mut u8, ndx_in_parent: usize) {
        // SAFETY: a valid array has these fields.
        unsafe {
            (*self.repr()).m_parent = parent;
            (*self.repr()).m_ndx_in_parent = ndx_in_parent as u32;
        }
    }
    /// `this` as an `ArrayParent*` (for `set_parent(this, ...)` from inside Array).
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn as_array_parent(self) -> *mut u8 {
        // SAFETY: the subobject is inside the array.
        unsafe { (&raw mut (*self.repr()).as_parent).cast() }
    }

    /// Set the cached type flags, without touching the header.
    ///
    /// # Safety
    /// Needs an attached array whose header says the same.
    #[inline]
    pub(crate) unsafe fn set_type_fields(self, is_inner_bptree_node: bool, has_refs: bool) {
        // SAFETY: a valid array has these fields.
        unsafe {
            (*self.repr()).m_is_inner_bptree_node = is_inner_bptree_node;
            (*self.repr()).m_has_refs = has_refs;
        }
    }

    /// Set the fields that depend on the element width.
    ///
    /// # Safety
    /// Needs a valid array whose node stores elements of `width` bits.
    #[inline]
    pub(crate) unsafe fn set_width_cache(self, width: usize) {
        let (lbound, ubound) = format::bounds_for_width(width);
        let a = self.repr();
        // SAFETY: a valid array has these fields.
        unsafe {
            (*a).m_lbound = lbound;
            (*a).m_ubound = ubound;
            (*a).m_width = width as u8;
        }
    }

    /// Point the array at the node `mem` and cache its header, except for the
    /// width.
    ///
    /// # Safety
    /// Needs a valid array. `mem` must be a node with a readable header.
    #[inline]
    pub(crate) unsafe fn attach_node(self, mem: MemRef) {
        let a = self.repr();
        // SAFETY: a valid array has these fields; the caller guarantees the header.
        unsafe {
            let header = header_at(mem.addr);
            (*a).m_ref = mem.r#ref;
            (*a).m_data = get_data_from_header(mem.addr);
            (*a).m_size = header.size();
            (*a).m_context_flag = header.context_flag();
            self.set_type_fields(header.is_inner_bptree_node(), header.has_refs());
        }
    }
}

// The node's memory, as slices and references.
impl ArrayPtr {
    /// `Node::is_attached()`
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn is_attached(self) -> bool {
        // SAFETY: same contract.
        !unsafe { self.data() }.is_null()
    }

    /// `Node::get_header()`
    ///
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub unsafe fn header(self) -> *mut u8 {
        // SAFETY: `m_data` points just past the header, in the same allocation.
        unsafe { self.data().sub(HEADER_SIZE) }
    }

    /// The node's header.
    ///
    /// # Safety
    /// Needs an attached array. The node must not be modified, moved or freed
    /// while the reference is in use.
    #[inline]
    pub(crate) unsafe fn header_ref<'a>(self) -> &'a Header {
        // SAFETY: an attached array has a readable header; the caller keeps it
        // unmodified.
        unsafe { header_at(self.header()) }
    }

    /// The node's header, for writing.
    ///
    /// # Safety
    /// Needs a writable array. The header must not be used in any other way while
    /// the reference is in use.
    #[inline]
    pub(crate) unsafe fn header_mut<'a>(self) -> &'a mut Header {
        // SAFETY: a writable node is mapped for writing and used by this array
        // alone; the caller keeps the borrow exclusive.
        unsafe { &mut *self.header().cast::<Header>() }
    }

    /// The array's elements.
    ///
    /// # Safety
    /// Needs an attached array. The node must not be modified, moved or freed
    /// while the view is in use.
    #[inline]
    pub(crate) unsafe fn elements<'a>(self) -> Elements<'a> {
        // SAFETY: an attached node stores `size` elements of `width`, padded to 8
        // bytes, after its header; the caller keeps them unmodified.
        unsafe {
            let (size, width) = (self.size(), self.width() as usize);
            let len = self.header_ref().payload_len(size, width);
            Elements::new(core::slice::from_raw_parts(self.data(), len), width, size)
        }
    }

    /// The node's whole payload area, up to its capacity.
    ///
    /// # Safety
    /// Needs a writable array. The payload must not be used in any other way
    /// while the slice is in use.
    #[inline]
    pub(crate) unsafe fn payload_mut<'a>(self) -> &'a mut [u8] {
        // SAFETY: the header of a writable node holds its allocated size, and the
        // payload fills the rest of the allocation; the caller keeps the borrow
        // exclusive.
        unsafe {
            let len = self.header_ref().capacity() - HEADER_SIZE;
            core::slice::from_raw_parts_mut(self.data(), len)
        }
    }

    /// `Node::get_mem()` → `MemRef(get_header_from_data(m_data), m_ref, m_alloc)`
    ///
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub unsafe fn get_mem(self) -> MemRef {
        // SAFETY: same contract.
        unsafe { MemRef { addr: self.header(), r#ref: self.r#ref() } }
    }
}

// The inline members of `Node` and `Array`.
impl ArrayPtr {
    /// `Node::is_read_only()`
    ///
    /// # Safety
    /// Needs an attached array.
    #[inline]
    pub unsafe fn is_read_only(self) -> bool {
        // SAFETY: a valid array holds a valid allocator.
        unsafe { alloc_is_read_only(self.alloc_ptr(), self.r#ref()) }
    }

    /// `Node::copy_on_write()` (REALM_ENABLE_MEMDEBUG is 0). Makes the array
    /// writable.
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent.
    #[inline]
    pub unsafe fn copy_on_write(self) {
        // SAFETY: same contract.
        unsafe {
            if self.is_read_only() {
                crate::node::node_do_copy_on_write(self.0, 0);
            }
        }
    }

    /// `NodeHeader::set_size_in_header` via `Node::set_header_size`.
    ///
    /// # Safety
    /// Needs a writable array that holds `value` elements.
    #[inline]
    pub unsafe fn set_header_size(self, value: usize) {
        // SAFETY: the array is writable, and the borrow ends with this statement.
        unsafe { self.header_mut() }.set_size(value);
    }

    /// `Array::set_context_flag(bool)`
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent.
    #[inline]
    pub unsafe fn set_context_flag(self, value: bool) {
        // SAFETY: the array is writable after `copy_on_write`.
        unsafe {
            if self.context_flag_field() != value {
                self.copy_on_write();
                (*self.repr()).m_context_flag = value;
                self.header_mut().set_context_flag(value);
            }
        }
    }

    /// `Array::alloc(size_t, size_t)` (inline): `Node::alloc` then refresh the
    /// width cache. Makes the array writable, with room for `init_size` elements
    /// of `new_width`.
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent.
    #[inline]
    pub unsafe fn alloc(self, init_size: usize, new_width: usize) {
        // SAFETY: same contract. The header knows how much the elements need.
        unsafe { self.alloc_payload(self.header_ref().payload_len(init_size, new_width), init_size, new_width) } // Throws
    }

    /// [`alloc`](Self::alloc) with room for at least `payload_len` bytes. In C++ the class of the array
    /// computes this (`calc_byte_len`), and all but `ArrayDecimal128` do it like the header.
    ///
    /// # Safety
    /// As for [`alloc`](Self::alloc). `payload_len` must be enough for the elements.
    pub(crate) unsafe fn alloc_payload(self, payload_len: usize, init_size: usize, new_width: usize) {
        // SAFETY: same contract; `node_alloc` leaves the array attached.
        unsafe {
            crate::node::node_alloc(self.0, payload_len, init_size, new_width); // Throws
            crate::array::update_width_cache_from_header(self.0);
        }
    }

    /// `Array::truncate(size_t)`
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent and at least
    /// `new_size` elements.
    #[inline]
    pub unsafe fn truncate(self, new_size: usize) {
        // SAFETY: same contract.
        unsafe { crate::array::truncate(self.0, new_size) }
    }

    /// `int64_t Array::get(size_t) const noexcept`
    ///
    /// # Safety
    /// Needs an attached array with more than `ndx` elements.
    #[inline]
    pub unsafe fn get(self, ndx: usize) -> i64 {
        // SAFETY: the element is inside the payload.
        unsafe { crate::array::get_direct_w(self.data(), self.width() as usize, ndx) }
    }

    /// `ref_type Array::get_as_ref(size_t) const noexcept` (`to_ref` is a cast).
    ///
    /// # Safety
    /// Needs an attached array with more than `ndx` elements.
    #[inline]
    pub unsafe fn get_as_ref(self, ndx: usize) -> usize {
        // SAFETY: same contract.
        unsafe { self.get(ndx) as usize }
    }

    /// `void Array::set(size_t, int64_t)` (out of line).
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent and more than `ndx`
    /// elements.
    #[inline]
    pub unsafe fn set(self, ndx: usize, value: i64) {
        // SAFETY: same contract.
        unsafe { crate::array::set(self.0, ndx, value) }
    }

    /// `void Array::set_as_ref(size_t, ref_type)` (out of line).
    ///
    /// # Safety
    /// As for [`ArrayPtr::set`].
    #[inline]
    pub unsafe fn set_as_ref(self, ndx: usize, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { crate::array::set_as_ref(self.0, ndx, r#ref) }
    }

    /// `void Array::insert(size_t, int_fast64_t)` (out of line).
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent.
    #[inline]
    pub unsafe fn insert(self, ndx: usize, value: i64) {
        // SAFETY: same contract.
        unsafe { crate::array::insert(self.0, ndx, value) }
    }

    /// `void Array::add(int_fast64_t)` → `insert(m_size, value)`.
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent.
    #[inline]
    pub unsafe fn add(self, value: i64) {
        // SAFETY: same contract.
        unsafe { self.insert(self.size(), value) }
    }

    /// `Node::get_ref_from_parent()`
    ///
    /// # Safety
    /// Needs a valid array with a live, non-null parent.
    #[inline]
    pub unsafe fn get_ref_from_parent(self) -> usize {
        // SAFETY: same contract.
        unsafe { child_ref_in(self.parent(), self.ndx_in_parent()) }
    }

    /// `Array::init_from_parent()` (inline) → `init_from_ref(get_ref_from_parent())`.
    ///
    /// # Safety
    /// Needs a valid array with a live, non-null parent that holds a valid ref.
    #[inline]
    pub unsafe fn init_from_parent(self) {
        // SAFETY: same contract.
        unsafe { self.init_from_ref(self.get_ref_from_parent()) }
    }

    /// `void Array::init_from_mem(MemRef) noexcept`
    ///
    /// # Safety
    /// Needs a valid array. `mem` must be a node in the array's allocator.
    #[inline]
    pub unsafe fn init_from_mem(self, mem: MemRef) {
        // SAFETY: same contract.
        unsafe { crate::array::init_from_mem(self.0, mem) }
    }

    /// `Array::init_from_ref(ref_type)` (inline).
    ///
    /// # Safety
    /// Needs a valid array. `ref` must be valid in the array's allocator.
    #[inline]
    pub unsafe fn init_from_ref(self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe {
            let addr = translate(self.alloc_ptr(), r#ref);
            self.init_from_mem(MemRef { addr, r#ref });
        }
    }

    /// `void Array::create(Type, bool context_flag, size_t length = 0, int_fast64_t
    /// value = 0)` (inline) → `create_array` → `Array::create(..., wtype_Bits, ...)`.
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn create(self, r#type: i32, context_flag: bool) {
        // SAFETY: same contract.
        unsafe { self.create_sized(r#type, context_flag, 0, 0) }
    }

    /// `void Array::create(Type, bool context_flag, size_t length, int_fast64_t
    /// value)` (inline) with explicit length and fill value.
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn create_sized(self, r#type: i32, context_flag: bool, length: usize, value: i64) {
        // SAFETY: a valid array holds a valid allocator, and `create_static`
        // returns a new node in it.
        unsafe {
            let mem = create_static(r#type, context_flag, L::NodeHeader_wtype_Bits, length, value, self.alloc_ptr());
            self.init_from_mem(mem);
        }
    }

    /// `Node::detach()`
    ///
    /// # Safety
    /// Needs a valid array.
    #[inline]
    pub unsafe fn detach(self) {
        // SAFETY: same contract; null is always allowed.
        unsafe { self.set_data_field(ptr::null_mut()) }
    }

    /// `Node::destroy() noexcept` (inline): free only this node.
    ///
    /// # Safety
    /// Needs a valid array. If it is attached, nothing may use its node after
    /// this call.
    #[inline]
    pub unsafe fn destroy(self) {
        // SAFETY: the node came from the array's allocator, and the array is
        // detached before anything else can reach it.
        unsafe {
            if !self.is_attached() {
                return;
            }
            allocator_free(self.alloc_ptr(), self.r#ref(), self.header());
            self.detach();
        }
    }

    /// `void Array::destroy_deep() noexcept` (inline).
    ///
    /// # Safety
    /// Needs a valid array. If it is attached, nothing may use its node, or any
    /// node below it, after this call.
    #[inline]
    pub unsafe fn destroy_deep(self) {
        // SAFETY: same contract, for the children and then for the node itself.
        unsafe {
            if !self.is_attached() {
                return;
            }
            if self.has_refs() {
                crate::array::destroy_children(self.0, 0);
            }
            self.destroy();
        }
    }

    /// `Node::update_parent()`
    ///
    /// # Safety
    /// Needs a valid array with a live or null parent.
    #[inline]
    pub unsafe fn update_parent(self) {
        // SAFETY: same contract.
        unsafe {
            let parent = self.parent();
            if parent.is_null() {
                (*self.repr()).m_missing_parent_update = true;
                return;
            }
            update_child_ref_in(parent, self.ndx_in_parent(), self.r#ref()); // Throws
        }
    }

    /// `void Array::erase(size_t)` (inline).
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent and more than `ndx`
    /// elements.
    #[inline]
    pub unsafe fn erase(self, ndx: usize) {
        // SAFETY: `move_range` makes the array writable; one element fewer fits.
        unsafe {
            crate::array::move_range(self.0, ndx + 1, self.size(), ndx);
            self.set_size_field(self.size() - 1);
            self.set_header_size(self.size());
        }
    }

    /// `void Array::erase(size_t begin, size_t end)` (inline).
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent, and
    /// `begin <= end <= size`.
    #[inline]
    pub unsafe fn erase_range(self, begin: usize, end: usize) {
        if begin == end {
            return;
        }
        // SAFETY: `move_range` makes the array writable; fewer elements fit.
        unsafe {
            crate::array::move_range(self.0, end, self.size(), begin);
            self.set_size_field(self.size() - (end - begin));
            self.set_header_size(self.size());
        }
    }

    /// `size_t Array::find_first(int64_t value, size_t begin, size_t end) const`
    ///
    /// # Safety
    /// Needs an attached array. `end` must be at most its size, or `usize::MAX`.
    #[inline]
    pub unsafe fn find_first(self, value: i64, begin: usize, end: usize) -> usize {
        // SAFETY: same contract.
        unsafe { crate::array::find_first(self.0, value, begin, end) }
    }

    /// `void Array::truncate_and_destroy_children(size_t)`
    ///
    /// # Safety
    /// As for [`ArrayPtr::truncate`]. Nothing may use the removed children, or
    /// any node below them, after this call.
    #[inline]
    pub unsafe fn truncate_and_destroy_children(self, new_size: usize) {
        // SAFETY: same contract.
        unsafe { crate::array::truncate_and_destroy_children(self.0, new_size) }
    }
}

/// `Array a(alloc);` on the Rust stack. The destructor does nothing.
#[repr(C, align(8))]
pub struct StackArray {
    buf: [u8; L::Array_SIZE],
}

impl StackArray {
    /// # Safety
    /// `alloc` must be a valid allocator for as long as the array is used.
    pub unsafe fn new(alloc: *const u8) -> Self {
        let mut s = StackArray { buf: [0; L::Array_SIZE] };
        // SAFETY: the buffer has the size and alignment of an `Array`.
        unsafe { construct_array_at(s.buf.as_mut_ptr(), alloc) };
        s
    }
    /// Valid only while `self` is not moved.
    pub fn ptr(&mut self) -> ArrayPtr {
        ArrayPtr(self.buf.as_mut_ptr())
    }
}

/// `Array(alloc)` at `p`: not attached. The classes derived from `Array` have no functions of their own that a
/// child or parent of the array calls, so this is their base too.
///
/// # Safety
/// `p` must be writable for `Array_SIZE` bytes and aligned to 8. `alloc` is as for [`StackArray::new`].
#[inline]
pub unsafe fn construct_array_at(p: *mut u8, alloc: *const u8) {
    let a = p.cast::<Array>();
    // SAFETY: the caller guarantees the memory. Zero is a valid value for the other fields.
    unsafe {
        ptr::write_bytes(a, 0, 1);
        (*a).as_parent = ArrayParent(&raw const ARRAY_AS_PARENT);
        (*a).m_alloc = alloc;
    }
}
