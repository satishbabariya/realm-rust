//! Port of `upstream/src/realm/array_unsigned.cpp`.
//!
//! `ArrayUnsigned : public Node` is a byte-aligned unsigned integer array
//! (widths 8/16/32/64) used for cluster keys and other compact unsigned
//! columns. Its width rules are its own, not `Array`'s:
//!
//! - `bit_width(v)` picks 8, 16, 32 or 64. It never picks a sub-byte width and
//!   it is not signed.
//! - The array widens when a value exceeds `m_ubound` (= max for the current
//!   width). It never narrows, except that `truncate(0)` resets to width 8.
//! - `insert` with expansion rewrites every element at the new width, moving
//!   from the top down and then from the insertion point down.
//!
//! The width and the element bytes are both on disk.
//!
//! ## Symbols
//!
//! 10 sole symbols, all defined here. `ArrayUnsigned` has no virtual functions
//! of its own, so it has no vtable of its own. The inline helpers `alloc`
//! (= `Node::alloc` + `set_width`), `init_from_mem`, `init_from_ref`,
//! `bit_width`, `_get` and `_set` are mirrored. `Node::alloc`, `create_node` and
//! `do_copy_on_write` are called.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::mem::offset_of;
use core::{ptr, slice};

use crate::abi::array::{header_at, node_alloc, translate, ArrayPtr, MemRef, HEADER_SIZE};
use crate::abi::layout as L;
use crate::node::create_node as node_create_node;
use crate::unsigned_ints as ints;

const _: () = assert!(L::ArrayUnsigned_SIZE == 64);
const _: () = assert!(L::ArrayUnsigned_m_width >= L::Node_SIZE - 8 && L::ArrayUnsigned_m_ubound >= L::Node_SIZE);

/// A C++ `ArrayUnsigned`. **Valid**, **attached** and **writable** mean the same as
/// for an [`ArrayPtr`].
///
/// The `Node` fields have the same offsets here and in `Array`, so `node` may be
/// used for them, but not for the fields that `Array` adds, such as its width.
#[derive(Clone, Copy)]
struct Unsigned {
    node: ArrayPtr,
}

impl Unsigned {
    #[inline]
    fn new(this: *mut u8) -> Self {
        Unsigned { node: ArrayPtr(this) }
    }

    /// # Safety
    /// Needs an attached array.
    #[inline]
    unsafe fn width(self) -> u8 {
        // SAFETY: attaching set this field.
        unsafe { *self.node.0.add(L::ArrayUnsigned_m_width) }
    }

    /// # Safety
    /// Needs an attached array.
    #[inline]
    unsafe fn ubound(self) -> u64 {
        // SAFETY: attaching set this field.
        unsafe { *self.node.0.add(L::ArrayUnsigned_m_ubound).cast() }
    }

    /// The bytes of the elements.
    ///
    /// # Safety
    /// Needs an attached array. The node must not change while the slice is in use.
    #[inline]
    unsafe fn payload<'a>(self) -> &'a [u8] {
        // SAFETY: an attached node stores `size` elements of `width` bits.
        unsafe {
            let bits = self.node.size() * usize::from(self.width());
            slice::from_raw_parts(self.node.data(), bits.div_ceil(8))
        }
    }

    /// Inline `alloc`: `Node::alloc` then `set_width(new_width)`. Makes the array
    /// writable, with room for `init_size` elements of `new_width`.
    ///
    /// # Safety
    /// Needs an attached array with a valid or null parent.
    #[inline]
    unsafe fn alloc(self, init_size: usize, new_width: u8) {
        // SAFETY: same contract.
        unsafe {
            node_alloc(self.node.0, init_size, usize::from(new_width)); // Throws
            set_width(self.node.0, u32::from(new_width));
        }
    }

    /// Inline `init_from_mem`: `Node::init_from_mem`, then the width from the header.
    ///
    /// # Safety
    /// Needs a valid array. `mem` must be a node in its allocator.
    #[inline]
    unsafe fn init_from_mem(self, mem: MemRef) {
        // SAFETY: a valid array has these fields; the payload follows the header.
        unsafe {
            let header = header_at(mem.addr);
            self.node.0.add(L::Array_m_ref).cast::<usize>().write(mem.r#ref);
            self.node.set_data_field(mem.addr.add(HEADER_SIZE));
            self.node.set_size_field(header.size());
            set_width(self.node.0, header.width() as u32);
        }
    }

    /// The first element for which `go_right` is false. It gets each element and
    /// `value`, as signed integers if the width is below 8, as C++ compares them.
    ///
    /// # Safety
    /// Needs an attached array.
    #[inline]
    unsafe fn bound(self, value: u64, unsigned: fn(u64, u64) -> bool, signed: fn(i64, i64) -> bool) -> usize {
        // SAFETY: nothing changes the node during the search.
        let (payload, width, size) = unsafe { (self.payload(), self.width(), self.node.size()) };
        if width < 8 {
            return ints::partition_point(size, |i| signed(ints::get(payload, width, i) as i64, value as i64));
        }
        ints::partition_point(size, |i| unsigned(ints::get(payload, width, i), value))
    }
}

/// `void ArrayUnsigned::set_width(uint8_t)`
///
/// # Safety
/// `this` must be a valid `ArrayUnsigned`.
#[export_name = "_ZN5realm13ArrayUnsigned9set_widthEh"]
pub unsafe extern "C" fn set_width(this: *mut u8, width: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let width: u8 = width as u8;
    // SAFETY: the fields are inside the object.
    unsafe {
        this.add(L::ArrayUnsigned_m_ubound).cast::<u64>().write(ints::max_value(width));
        this.add(L::ArrayUnsigned_m_width).write(width);
    }
}

/// `void ArrayUnsigned::create(size_t initial_size, uint64_t ubound_value)`
///
/// # Safety
/// `this` must be a valid `ArrayUnsigned`.
#[export_name = "_ZN5realm13ArrayUnsigned6createEmm"]
pub unsafe extern "C-unwind" fn create(this: *mut u8, initial_size: usize, ubound_value: u64) {
    let a = Unsigned::new(this);
    // SAFETY: a valid array holds a valid allocator, and `create_node` returns a
    // new node in it.
    unsafe {
        let mem = node_create_node(
            initial_size,
            a.node.alloc_ptr(),
            0,
            L::NodeHeader_type_Normal,
            L::NodeHeader_wtype_Bits,
            i32::from(ints::bit_width(ubound_value)),
        ); // Throws
        a.init_from_mem(mem);
    }
}

/// `void ArrayUnsigned::update_from_parent() noexcept`
///
/// # Safety
/// `this` must be a valid `ArrayUnsigned` whose parent holds a valid ref.
#[export_name = "_ZN5realm13ArrayUnsigned18update_from_parentEv"]
pub unsafe extern "C" fn update_from_parent(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { init_from_ref(this, Unsigned::new(this).node.get_ref_from_parent()) }
}

/// `size_t ArrayUnsigned::lower_bound(uint64_t) const noexcept`
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned`.
#[export_name = "_ZNK5realm13ArrayUnsigned11lower_boundEm"]
pub unsafe extern "C" fn lower_bound(this: *mut u8, value: u64) -> usize {
    // SAFETY: same contract.
    unsafe { Unsigned::new(this).bound(value, |v, value| v < value, |v, value| v < value) }
}

/// `size_t ArrayUnsigned::upper_bound(uint64_t) const noexcept`
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned`.
#[export_name = "_ZNK5realm13ArrayUnsigned11upper_boundEm"]
pub unsafe extern "C" fn upper_bound(this: *mut u8, value: u64) -> usize {
    // SAFETY: same contract.
    unsafe { Unsigned::new(this).bound(value, |v, value| v <= value, |v, value| v <= value) }
}

/// `void ArrayUnsigned::insert(size_t ndx, uint64_t value)`
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned` with a valid or null parent and at
/// least `ndx` elements.
#[export_name = "_ZN5realm13ArrayUnsigned6insertEmm"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: u64) {
    let a = Unsigned::new(this);
    // SAFETY: `alloc` makes the array writable with room for one more element. The
    // payload is borrowed only after it returns.
    unsafe {
        let old_width = a.width();
        let expand = value > a.ubound();
        let new_width = if expand { ints::bit_width(value) } else { old_width };
        let old_size = a.node.size();

        a.node.copy_on_write(); // Throws
        a.alloc(old_size + 1, new_width); // Throws

        let payload = a.node.payload_mut();
        if expand {
            ints::widen(payload, old_width, new_width, old_size, Some(ndx));
        } else {
            let w = usize::from(new_width / 8);
            payload.copy_within(ndx * w..old_size * w, (ndx + 1) * w);
        }
        ints::set(payload, new_width, ndx, value);
    }
}

/// `void ArrayUnsigned::erase(size_t ndx)`
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned` with a valid or null parent and more
/// than `ndx` elements.
#[export_name = "_ZN5realm13ArrayUnsigned5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let a = Unsigned::new(this);
    // SAFETY: `copy_on_write` makes the array writable.
    unsafe {
        a.node.copy_on_write(); // Throws
        let (size, w) = (a.node.size(), usize::from(a.width() / 8));
        a.node.payload_mut().copy_within((ndx + 1) * w..size * w, ndx * w);
        a.node.set_size_field(size - 1);
        a.node.set_header_size(size - 1);
    }
}

/// `uint64_t ArrayUnsigned::get(size_t) const`
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned` with more than `index` elements.
#[export_name = "_ZNK5realm13ArrayUnsigned3getEm"]
pub unsafe extern "C" fn get(this: *mut u8, index: usize) -> u64 {
    let a = Unsigned::new(this);
    // SAFETY: nothing changes the node during the call.
    unsafe { ints::get(a.payload(), a.width(), index) }
}

/// `void ArrayUnsigned::set(size_t ndx, uint64_t value)`
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned` with a valid or null parent and more
/// than `ndx` elements.
#[export_name = "_ZN5realm13ArrayUnsigned3setEmm"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: u64) {
    let a = Unsigned::new(this);
    // SAFETY: `copy_on_write` and `alloc` make the array writable. The payload is
    // borrowed only after they return.
    unsafe {
        a.node.copy_on_write(); // Throws
        if value > a.ubound() {
            let (size, old_width, new_width) = (a.node.size(), a.width(), ints::bit_width(value));
            a.alloc(size, new_width); // Throws
            ints::widen(a.node.payload_mut(), old_width, new_width, size, None);
        }
        ints::set(a.node.payload_mut(), a.width(), ndx, value);
    }
}

/// `void ArrayUnsigned::truncate(size_t ndx)`
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned` with a valid or null parent and at
/// least `ndx` elements.
#[export_name = "_ZN5realm13ArrayUnsigned8truncateEm"]
pub unsafe extern "C-unwind" fn truncate(this: *mut u8, ndx: usize) {
    let a = Unsigned::new(this);
    // SAFETY: `copy_on_write` makes the array writable. As in C++, the size is set
    // first, so only the elements that stay are copied.
    unsafe {
        a.node.set_size_field(ndx);
        a.node.copy_on_write(); // Throws
        a.node.set_header_size(ndx);
        if ndx == 0 {
            set_width(this, 8);
            a.node.header_mut().set_width(8);
        }
    }
}

// --- The class as a struct ------------------------------------------------------

/// `realm::ArrayUnsigned`, as laid out by the C++ compiler. The functions above and those of
/// [`ArrayPtr`] use its fields.
#[repr(C)]
struct ArrayUnsigned {
    vptr: *const u8,
    m_data: *mut u8,
    m_ref: usize,
    m_alloc: *const u8,
    m_size: usize,
    m_parent: *mut u8,
    m_ndx_in_parent: u32,
    m_missing_parent_update: bool,
    m_width: u8,
    m_ubound: u64,
}

const _: () = {
    assert!(size_of::<ArrayUnsigned>() == L::ArrayUnsigned_SIZE);
    assert!(offset_of!(ArrayUnsigned, m_data) == L::Array_m_data);
    assert!(offset_of!(ArrayUnsigned, m_ref) == L::Array_m_ref);
    assert!(offset_of!(ArrayUnsigned, m_alloc) == L::Array_m_alloc);
    assert!(offset_of!(ArrayUnsigned, m_size) == L::Array_m_size);
    assert!(offset_of!(ArrayUnsigned, m_parent) == L::Array_m_parent);
    assert!(offset_of!(ArrayUnsigned, m_ndx_in_parent) == L::Array_m_ndx_in_parent);
    assert!(offset_of!(ArrayUnsigned, m_missing_parent_update) == L::Array_m_missing_parent_update);
    assert!(offset_of!(ArrayUnsigned, m_width) == L::ArrayUnsigned_m_width);
    assert!(offset_of!(ArrayUnsigned, m_ubound) == L::ArrayUnsigned_m_ubound);
};

/// An `ArrayUnsigned` in a C++ object. It makes the same promises as an
/// [`ArrayCell`](crate::abi::array::ArrayCell): it is valid, its parent is null or alive, and its
/// node is alive if it is attached. The methods panic if it is not attached or an index is out of
/// range.
#[repr(transparent)]
pub(crate) struct UnsignedCell(UnsafeCell<ArrayUnsigned>);

impl UnsignedCell {
    /// `ArrayUnsigned(alloc)`
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the array.
    pub(crate) unsafe fn new(vptr: *const u8, alloc: *const u8) -> Self {
        UnsignedCell(UnsafeCell::new(ArrayUnsigned {
            vptr,
            m_data: ptr::null_mut(),
            m_ref: 0,
            m_alloc: alloc,
            m_size: 0,
            m_parent: ptr::null_mut(),
            m_ndx_in_parent: 0,
            m_missing_parent_update: false,
            m_width: 0,
            m_ubound: 0,
        }))
    }

    fn raw(&self) -> *mut u8 {
        self.0.get().cast()
    }

    /// `set_parent(parent, ndx_in_parent)`
    ///
    /// # Safety
    /// As for [`ArrayPtr::set_parent`].
    pub(crate) unsafe fn set_parent(&self, parent: *mut u8, ndx_in_parent: usize) {
        // SAFETY: same contract.
        unsafe { ArrayPtr(self.raw()).set_parent(parent, ndx_in_parent) }
    }

    /// `init_from_ref(ref)`
    ///
    /// # Safety
    /// `ref` must be that of a node of this class in the allocator of the array.
    pub(crate) unsafe fn init_from_ref(&self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { init_from_ref(self.raw(), r#ref) }
    }

    /// `create(len, max)`: attaches the array to a new node, for values up to `max`.
    pub(crate) fn create(&self, len: usize, max: u64) {
        // SAFETY: the array is valid.
        unsafe { create(self.raw(), len, max) } // Throws
    }

    pub(crate) fn detach(&self) {
        // SAFETY: the array is valid.
        unsafe { ArrayPtr(self.raw()).detach() }
    }

    pub(crate) fn is_attached(&self) -> bool {
        // SAFETY: the array is valid.
        unsafe { ArrayPtr(self.raw()).is_attached() }
    }

    pub(crate) fn len(&self) -> usize {
        assert!(self.is_attached());
        // SAFETY: the array is valid.
        unsafe { ArrayPtr(self.raw()).size() }
    }

    /// `get_ref()`
    pub(crate) fn node_ref(&self) -> usize {
        assert!(self.is_attached());
        // SAFETY: the array is valid.
        unsafe { ArrayPtr(self.raw()).r#ref() }
    }

    pub(crate) fn get(&self, ndx: usize) -> u64 {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { get(self.raw(), ndx) }
    }

    pub(crate) fn set(&self, ndx: usize, value: u64) {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { set(self.raw(), ndx, value) } // Throws
    }

    pub(crate) fn insert(&self, ndx: usize, value: u64) {
        assert!(ndx <= self.len());
        // SAFETY: the array is attached and has the elements before this one.
        unsafe { insert(self.raw(), ndx, value) } // Throws
    }

    /// `add(value)`
    pub(crate) fn push(&self, value: u64) {
        self.insert(self.len(), value) // Throws
    }

    /// `erase(ndx)`
    pub(crate) fn remove(&self, ndx: usize) {
        assert!(ndx < self.len());
        // SAFETY: the array is attached and has this element.
        unsafe { erase(self.raw(), ndx) } // Throws
    }

    pub(crate) fn truncate(&self, len: usize) {
        assert!(len <= self.len());
        // SAFETY: the array is attached and has this many elements.
        unsafe { truncate(self.raw(), len) } // Throws
    }

    /// The index of the first element that is not below `value`. The array must be sorted.
    pub(crate) fn lower_bound(&self, value: u64) -> usize {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { lower_bound(self.raw(), value) }
    }

    /// `update_parent()`: gives the parent the ref of this array.
    pub(crate) fn update_parent(&self) {
        assert!(self.is_attached());
        // SAFETY: the parent of a valid array is null or alive.
        unsafe { ArrayPtr(self.raw()).update_parent() } // Throws
    }

    /// The index of the first element above `value`. The array must be sorted.
    pub(crate) fn upper_bound(&self, value: u64) -> usize {
        assert!(self.is_attached());
        // SAFETY: the array is attached.
        unsafe { upper_bound(self.raw(), value) }
    }

    /// `adjust(begin, size(), diff)`: adds `diff` to each element from `begin` on.
    pub(crate) fn adjust_from(&self, begin: usize, diff: i64) {
        for ndx in begin..self.len() {
            self.set(ndx, self.get(ndx).wrapping_add_signed(diff)); // Throws
        }
    }
}

// --- Inline members used by other ported units (bplustree.rs) -------------------

/// Inline `ArrayUnsigned::init_from_ref(ref_type)`.
///
/// # Safety
/// `this` must be a valid `ArrayUnsigned`, and `ref` a node in its allocator.
pub(crate) unsafe fn init_from_ref(this: *mut u8, r#ref: usize) {
    let a = Unsigned::new(this);
    // SAFETY: same contract.
    unsafe {
        let addr = translate(a.node.alloc_ptr(), r#ref);
        a.init_from_mem(MemRef { addr, r#ref });
    }
}

/// Inline `ArrayUnsigned::add(uint64_t)` → `insert(m_size, value)`.
///
/// # Safety
/// `this` must be an attached `ArrayUnsigned` with a valid or null parent.
pub(crate) unsafe fn add(this: *mut u8, value: u64) {
    // SAFETY: same contract.
    unsafe { insert(this, Unsigned::new(this).node.size(), value) }
}

/// Inline `ArrayUnsigned::adjust(size_t begin, size_t end, int64_t diff)`:
/// `set(i, get(i) + diff)` for each index, nothing when `diff == 0`.
///
/// # Safety
/// As for [`set`], for every index in `begin..end`.
pub(crate) unsafe fn adjust_range(this: *mut u8, begin: usize, end: usize, diff: i64) {
    if diff == 0 {
        return;
    }
    for i in begin..end {
        // SAFETY: same contract.
        unsafe { set(this, i, get(this, i).wrapping_add_signed(diff)) };
    }
}
