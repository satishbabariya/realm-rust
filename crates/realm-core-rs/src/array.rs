//! Port of `realm/array.cpp`: the integer array that every node in a `.realm`
//! file is built from.
//!
//! The format decisions made here:
//! - **element width**: `bit_width(v)` picks 0/1/2/4/8/16/32/64 bits. Widths are
//!   signed above 4 bits. An array only widens, either when `insert`/`set`
//!   meet a value outside `[m_lbound, m_ubound]` or through
//!   `do_ensure_minimum_width`. Only `truncate(0)` drops the width back to 0.
//! - **bit packing**: widths below 8 pack little-endian within each byte.
//!   Widths of 8 bits and more are native little-endian integers
//!   (`get_direct`/`set_direct`).
//! - **create**: capacity is `max(calc_aligned_byte_size, initial_capacity)`.
//!   Data is filled only when the fill value is non-zero.
//! - **write**: `do_write_shallow` writes header and payload with the checksum
//!   `"AAAA"`. `do_write_deep` writes the children first, then a fresh copy of
//!   this array holding the new refs. This is the compaction path behind every
//!   commit.
//! - **clone**: a leaf is copied byte for byte with capacity set to its byte
//!   size. An array with refs is rebuilt by `add()`, so its width is
//!   recomputed.
//!
//! The element packing itself is safe code in `format.rs`, and access to the C++
//! object goes through `ArrayPtr` in `abi/array.rs`, which also defines the terms
//! the safety comments use: *valid*, *attached* and *writable* arrays, *valid*
//! allocators and refs.
//!
//! Also here: the out-of-line `QueryState*::match` functions plus the RTTI of `QueryStateBase` and
//! the vtable and RTTI of `QueryStateCount`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::array::{
    destroy_deep_ref, get_size_from_header, header_at, read_element, stack_array, translate, vtable_fn, ArrayPtr, MemRef,
    HEADER_SIZE,
};
use crate::abi::layout as L;
use crate::cxx::operator_delete;
use crate::format::{self, with_width};
use crate::libstdcxx::StdVec;
use crate::node::{allocator_alloc, init_header};
use core::mem::{offset_of, size_of};

pub(crate) use crate::abi::array::alloc_is_read_only;

extern "C-unwind" {
    #[link_name = "_ZNSt14overflow_errorC1EPKc"]
    fn overflow_error_ctor(this: *mut u8, what: *const u8);
}
extern "C" {
    #[link_name = "_ZTISt14overflow_error"]
    static TYPEINFO_OVERFLOW_ERROR: u8;
    #[link_name = "_ZNSt14overflow_errorD1Ev"]
    fn overflow_error_dtor(this: *mut u8);
}

const TYPE_INNER_BPTREE_NODE: i32 = L::NodeHeader_type_InnerBptreeNode;
const TYPE_HAS_REFS: i32 = L::NodeHeader_type_HasRefs;
const NOT_FOUND: usize = usize::MAX;

/// `(is_inner_bptree_node, has_refs)` for a `NodeHeader::Type`.
const fn type_flags(r#type: i32) -> (bool, bool) {
    match r#type {
        TYPE_INNER_BPTREE_NODE => (true, true),
        TYPE_HAS_REFS => (false, true),
        _ => (false, false),
    }
}

/// The ref in an element of an array with refs. Zero is an empty subtree and an
/// odd value is a tagged integer: neither is a ref.
#[inline]
const fn as_ref(value: i64) -> Option<usize> {
    if value != 0 && value & 1 == 0 {
        Some(value as usize)
    } else {
        None
    }
}

/// `this` as a handle, for the `const` members.
#[inline]
fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut())
}

/// `Array::ensure_minimum_width(value)` (inline)
///
/// # Safety
/// Needs an attached array with a valid or null parent.
#[inline]
pub(crate) unsafe fn ensure_minimum_width(this: *mut u8, value: i64) {
    // SAFETY: same contract.
    unsafe {
        let (lbound, ubound) = arr(this).bounds();
        if value < lbound || value > ubound {
            do_ensure_minimum_width(this, value);
        }
    }
}

/// `Array::get_byte_size()` (inline)
///
/// # Safety
/// Needs an attached array.
#[inline]
pub(crate) unsafe fn get_byte_size(this: *const u8) -> usize {
    // SAFETY: same contract; the header reference ends with this statement.
    unsafe {
        let a = arr(this);
        HEADER_SIZE + a.header_ref().payload_len(a.size(), a.width() as usize)
    }
}

/// `get_direct(data, width, ndx)` (REALM_TEMPEX dispatch)
///
/// # Safety
/// The bytes holding element `ndx` of the payload at `data` must be readable.
#[inline]
pub(crate) unsafe fn get_direct_w(data: *const u8, width: usize, ndx: usize) -> i64 {
    // SAFETY: same contract.
    with_width!(width, W => unsafe { read_element::<W>(data, ndx) })
}

// --- Array members ----------------------------------------------------------

/// `static size_t Array::bit_width(int64_t)`
pub extern "C" fn bit_width(v: i64) -> usize {
    format::bit_width(v)
}

/// `void Array::update_width_cache_from_header() noexcept`
///
/// # Safety
/// Needs an attached array.
pub unsafe extern "C" fn update_width_cache_from_header(this: *mut u8) {
    // SAFETY: the width comes from the array's own header.
    unsafe { arr(this).set_width_cache(arr(this).header_ref().width()) }
}

/// `void Array::init_from_mem(MemRef) noexcept`
///
/// # Safety
/// Needs a valid array. `mem` must be a node in the array's allocator.
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    // SAFETY: same contract; the array is attached once `attach_node` returns.
    unsafe {
        arr(this).attach_node(mem);
        update_width_cache_from_header(this);
    }
}

/// `void Array::set_type(Type)`
///
/// # Safety
/// Needs an attached array with a valid or null parent.
pub unsafe fn set_type(this: *mut u8, r#type: i32) {
    let a = arr(this);
    let (inner, has_refs) = type_flags(r#type);
    // SAFETY: the array is writable after `copy_on_write`.
    unsafe {
        a.copy_on_write();
        a.set_type_fields(inner, has_refs);
        a.header_mut().set_type_flags(inner, has_refs);
    }
}

/// `void Array::destroy_children(size_t offset) noexcept`
///
/// # Safety
/// Needs an attached array with refs and at least `offset` elements. Nothing may
/// use the children from `offset` on, or any node below them, after this call.
pub unsafe extern "C" fn destroy_children(this: *mut u8, offset: usize) {
    // SAFETY: freeing the children does not modify this array's own node.
    let (elements, alloc) = unsafe { (arr(this).elements(), arr(this).alloc_ptr()) };
    for r#ref in (offset..elements.len()).filter_map(|i| as_ref(elements.get(i))) {
        // SAFETY: the elements of an array with refs are valid refs in its own
        // allocator, and the caller gives up the children.
        unsafe { destroy_deep_ref(r#ref, alloc) };
    }
}

/// `ref_type Array::do_write_shallow(_impl::ArrayWriterBase&) const`
///
/// # Safety
/// Needs an attached array and a live C++ `ArrayWriterBase` at `out`.
pub unsafe fn do_write_shallow(this: *const u8, out: *mut u8) -> usize {
    type WriteArray = unsafe extern "C-unwind" fn(*mut u8, *const u8, usize, u32) -> usize;
    const DUMMY_CHECKSUM: u32 = 0x4141_4141; // "AAAA"
    // SAFETY: the slot has this signature in every `ArrayWriterBase`, and the
    // node is readable for its byte size.
    unsafe {
        let write_array = vtable_fn::<WriteArray>(out, L::ArrayWriterBase_write_array_VSLOT);
        write_array(out, arr(this).header(), get_byte_size(this), DUMMY_CHECKSUM)
    }
}

/// `static ref_type Array::write(ref_type, Allocator&, ArrayWriterBase&, bool)` (inline)
///
/// # Safety
/// Needs a valid allocator, a valid ref in it, and a live C++ `ArrayWriterBase` at
/// `out`.
pub(crate) unsafe fn write_ref(r#ref: usize, alloc: *const u8, out: *mut u8, only_if_modified: bool) -> usize {
    // SAFETY: same contract. The local array stays in place while its handle is
    // used.
    unsafe {
        if only_if_modified && alloc_is_read_only(alloc, r#ref) {
            return r#ref;
        }
        let mut array = stack_array(alloc);
        let a = array.ptr();
        a.init_from_ref(r#ref);
        if a.has_refs() {
            do_write_deep(a.0, out, only_if_modified as u32)
        } else {
            do_write_shallow(a.0, out)
        }
    }
}

/// `ref_type Array::do_write_deep(_impl::ArrayWriterBase&, bool) const`
///
/// # Safety
/// Needs an attached array with refs, valid in its own allocator, and a live C++
/// `ArrayWriterBase` at `out`.
pub unsafe fn do_write_deep(this: *const u8, out: *mut u8, only_if_modified: u32) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let only_if_modified: bool = only_if_modified as u8 != 0;
    let a = arr(this);
    // SAFETY: writing does not modify this array. The temporary array stays in
    // place while its handle is used, and nothing else refers to its node.
    unsafe {
        // Temp array for the updated refs, on the default (malloc) allocator.
        let mut new_array = stack_array(crate::alloc::get_default());
        let na = new_array.ptr();
        let r#type = if a.is_inner_bptree_node() { TYPE_INNER_BPTREE_NODE } else { TYPE_HAS_REFS };
        na.create(r#type, a.context_flag_field());

        // First write out all sub-arrays.
        for value in a.elements().iter() {
            let new_value = match as_ref(value) {
                Some(r#ref) => write_ref(r#ref, a.alloc_ptr(), out, only_if_modified) as i64,
                None => value,
            };
            na.add(new_value);
        }

        let new_ref = do_write_shallow(na.0, out);
        // ShallowArrayDestroyGuard: free the temporary.
        na.destroy();
        new_ref
    }
}

/// `void Array::move(size_t begin, size_t end, size_t dest_begin)`
///
/// # Safety
/// Needs an attached array with a valid or null parent.
pub unsafe fn move_range(this: *mut u8, begin: usize, end: usize, dest_begin: usize) {
    let a = arr(this);
    // SAFETY: the array is writable after `copy_on_write`, and the payload is
    // borrowed only here.
    let (width, multiply, payload) = unsafe {
        a.copy_on_write();
        (a.width() as usize, a.header_ref().is_multiply(), a.payload_mut())
    };
    let bits_per_elem = if multiply { width * 8 } else { width };
    if bits_per_elem < 8 {
        format::copy_down(payload, width, begin..end, dest_begin);
    } else if begin < end {
        // realm::safe_copy_n is std::copy_n, which copies nothing for a negative
        // count. That happens: `ArrayMixed::erase` erases from its keys array
        // even when that array ends before `ndx`, so `begin` is past `end`.
        let bytes_per_elem = bits_per_elem / 8;
        payload.copy_within(begin * bytes_per_elem..end * bytes_per_elem, dest_begin * bytes_per_elem);
    }
}

/// `void Array::move(Array& dst, size_t ndx)`
///
/// # Safety
/// Needs two different attached arrays with valid or null parents. `this` must
/// have at least `ndx` elements.
pub unsafe extern "C-unwind" fn move_to(this: *mut u8, dst: *mut u8, ndx: usize) {
    let (a, d) = (arr(this), arr(dst));
    // SAFETY: `alloc` makes `dst` writable, with room for the moved elements. The
    // arrays have different nodes, so the two borrows do not overlap.
    unsafe {
        let dest_begin = d.size();
        let new_size = dest_begin + (a.size() - ndx);
        d.copy_on_write();
        ensure_minimum_width(dst, a.bounds().1);
        d.alloc(new_size, d.width() as usize);

        let (from, to, width) = (a.elements(), d.payload_mut(), d.width() as usize);
        for i in ndx..from.len() {
            format::set_w(to, width, dest_begin + (i - ndx), from.get(i));
        }

        truncate(this, ndx);
    }
}

/// `void Array::set(size_t ndx, int64_t value)`
///
/// # Safety
/// Needs an attached array with a valid or null parent and more than `ndx`
/// elements.
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: i64) {
    let a = arr(this);
    // SAFETY: the element is inside the payload, and the array is writable after
    // `copy_on_write`.
    unsafe {
        if get_direct_w(a.data(), a.width() as usize, ndx) == value {
            return;
        }
        a.copy_on_write();
        ensure_minimum_width(this, value);
        format::set_w(a.payload_mut(), a.width() as usize, ndx, value);
    }
}

/// `void Array::set_as_ref(size_t ndx, ref_type ref)`
///
/// # Safety
/// As for [`set`].
pub unsafe extern "C-unwind" fn set_as_ref(this: *mut u8, ndx: usize, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { set(this, ndx, r#ref as i64) }
}

/// `size_t Array::blob_size() const noexcept`
///
/// # Safety
/// Needs an attached array. If its context flag is set, its elements must be
/// valid refs.
pub unsafe extern "C" fn blob_size(this: *const u8) -> usize {
    let a = arr(this);
    // SAFETY: nothing here modifies a node.
    unsafe {
        if !a.context_flag_field() {
            return a.size();
        }
        a.elements().iter().map(|r| get_size_from_header(translate(a.alloc_ptr(), r as usize))).sum()
    }
}

/// `void Array::insert(size_t ndx, int_fast64_t value)`
///
/// # Safety
/// Needs an attached array with a valid or null parent.
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: i64) {
    let a = arr(this);
    // SAFETY: `alloc` makes the array writable, and the payload is borrowed only
    // here, after it.
    let (old_width, old_size, expand, new_width, payload) = unsafe {
        let (old_width, old_size) = (a.width() as usize, a.size());
        let (lbound, ubound) = a.bounds();
        let expand = value < lbound || value > ubound;
        a.alloc(old_size + 1, if expand { bit_width(value) } else { old_width });
        (old_width, old_size, expand, a.width() as usize, a.payload_mut())
    };

    // Move the values above the insertion point (expanding them if needed).
    // `ndx` can be past the end: ArrayMixed's keys array is only grown up to the
    // last keyed row (`set_key`), so `ArrayMixed::insert` reaches this with a
    // larger index. There is nothing to move then.
    if expand || old_width < 8 {
        format::widen(payload, old_width, new_width, ndx..old_size, 1);
    } else if ndx < old_size {
        // Byte-sized and not expanding: copy_backward.
        let w = old_width / 8;
        payload.copy_within(ndx * w..old_size * w, (ndx + 1) * w);
    }

    format::set_w(payload, new_width, ndx, value);

    // Expand the values below the insertion point.
    if expand {
        format::widen(payload, old_width, new_width, 0..ndx, 0);
    }
}

/// Set the size of an array that is losing elements.
///
/// # Safety
/// Needs a writable array with at least `new_size` elements.
unsafe fn shrink(a: ArrayPtr, new_size: usize) {
    // SAFETY: the array is writable, and each header borrow ends with its
    // statement.
    unsafe {
        a.set_size_field(new_size);
        a.set_header_size(new_size);
        // A fully cleared array drops back to width 0.
        if new_size == 0 {
            a.header_mut().clear_width();
            update_width_cache_from_header(a.0);
        }
    }
}

/// `void Array::truncate(size_t new_size)`
///
/// # Safety
/// Needs an attached array with a valid or null parent and at least `new_size`
/// elements.
pub unsafe extern "C-unwind" fn truncate(this: *mut u8, new_size: usize) {
    let a = arr(this);
    // SAFETY: the array is writable after `copy_on_write`.
    unsafe {
        if new_size == a.size() {
            return;
        }
        a.copy_on_write();
        shrink(a, new_size);
    }
}

/// `void Array::truncate_and_destroy_children(size_t new_size)`
///
/// # Safety
/// As for [`truncate`]. Nothing may use the removed children, or any node below
/// them, after this call.
pub unsafe extern "C-unwind" fn truncate_and_destroy_children(this: *mut u8, new_size: usize) {
    let a = arr(this);
    // SAFETY: the array is writable after `copy_on_write`, and the caller gives up
    // the removed children.
    unsafe {
        if new_size == a.size() {
            return;
        }
        a.copy_on_write();
        if a.has_refs() {
            destroy_children(this, new_size);
        }
        shrink(a, new_size);
    }
}

/// `void Array::do_ensure_minimum_width(int_fast64_t value)`
///
/// # Safety
/// Needs an attached array with a valid or null parent. `value` must not fit the
/// current width.
pub unsafe fn do_ensure_minimum_width(this: *mut u8, value: i64) {
    let a = arr(this);
    // SAFETY: `alloc` makes the array writable, and the payload is borrowed only
    // here, after it.
    let (old_width, new_width, size, payload) = unsafe {
        let old_width = a.width() as usize;
        a.alloc(a.size(), bit_width(value));
        (old_width, a.width() as usize, a.size(), a.payload_mut())
    };
    format::widen(payload, old_width, new_width, 0..size, 0);
}

/// `int64_t Array::sum(size_t start, size_t end) const`. The C++ sums in
/// SSE lanes and popcounts; the result is the same wrapping sum.
///
/// # Safety
/// Needs an attached array. `end` must be at most its size, or `NOT_FOUND`.
pub unsafe extern "C" fn sum(this: *const u8, start: usize, end: usize) -> i64 {
    // SAFETY: nothing modifies the array during the call.
    let elements = unsafe { arr(this).elements() };
    elements.sum(start..if end == NOT_FOUND { elements.len() } else { end })
}

/// `static size_t Array::calc_aligned_byte_size(size_t size, int width)`. Throws
/// `std::overflow_error`.
pub fn calc_aligned_byte_size(size: usize, width: i32) -> usize {
    let max = usize::MAX & !7usize; // room for upwards 8-byte alignment
    let (overflow, byte_size) = if width < 8 {
        let payload = size.div_ceil(8 / width as usize);
        (payload > max - HEADER_SIZE, HEADER_SIZE.wrapping_add(payload))
    } else {
        let bytes_per_elem = width as usize / 8;
        (
            size > (max - HEADER_SIZE) / bytes_per_elem,
            HEADER_SIZE.wrapping_add(size.wrapping_mul(bytes_per_elem)),
        )
    };
    if overflow {
        throw_byte_size_overflow();
    }
    ((byte_size - 1) | 7) + 1
}

/// `throw std::overflow_error("Byte size overflow")`
#[cold]
fn throw_byte_size_overflow() -> ! {
    // SAFETY: the storage has the size of a `std::overflow_error` (16 bytes), is
    // constructed before it is thrown, and is thrown with that class's typeinfo
    // and destructor.
    unsafe {
        let pe = crate::cxx::PendingException::new(16);
        overflow_error_ctor(pe.ptr(), c"Byte size overflow".as_ptr().cast());
        pe.throw(&raw const TYPEINFO_OVERFLOW_ERROR, overflow_error_dtor)
    }
}

/// `static MemRef Array::create(Type, bool context_flag, WidthType, size_t
/// size, int_fast64_t value, Allocator&)`
///
/// # Safety
/// `alloc` must be a valid allocator.
pub unsafe extern "C-unwind" fn create(
    r#type: i32,
    context_flag: u32,
    width_type: i32,
    size: usize,
    value: i64,
    alloc: *const u8,
) -> MemRef {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let context_flag: bool = context_flag as u8 != 0;
    let (inner, has_refs) = type_flags(r#type);

    let mut width = 0;
    let mut used = HEADER_SIZE;
    if value != 0 {
        width = bit_width(value);
        used = calc_aligned_byte_size(size, width as i32);
    }
    let byte_size = used.max(L::Array_initial_capacity);
    // SAFETY: the new node has `byte_size` bytes, and nothing else refers to it.
    let (mem, payload) = unsafe {
        let mem = allocator_alloc(alloc, byte_size);
        init_header(mem.addr, inner, has_refs, context_flag, width_type, width as i32, size, byte_size);
        let data = mem.addr.add(HEADER_SIZE);
        (mem, core::slice::from_raw_parts_mut(data, byte_size - HEADER_SIZE))
    };
    if value != 0 {
        for i in 0..size {
            format::set_w(payload, width, i, value);
        }
    }
    mem
}

/// `static int_fast64_t Array::get(const char* header, size_t ndx) noexcept`
///
/// # Safety
/// `header` must point to a readable node with more than `ndx` elements.
pub unsafe extern "C" fn get_from_header(header: *const u8, ndx: usize) -> i64 {
    // SAFETY: the element is inside the payload.
    unsafe { get_direct_w(header.add(HEADER_SIZE), header_at(header).width(), ndx) }
}

#[repr(C)]
pub struct PairI64 {
    pub(crate) first: i64,
    pub(crate) second: i64,
}

/// `static std::pair<int64_t, int64_t> Array::get_two(const char* header, size_t ndx) noexcept`
///
/// # Safety
/// `header` must point to a readable node with more than `ndx + 1` elements.
pub unsafe extern "C" fn get_two(header: *const u8, ndx: usize) -> PairI64 {
    // SAFETY: both elements are inside the payload.
    unsafe { PairI64 { first: get_from_header(header, ndx), second: get_from_header(header, ndx + 1) } }
}

/// `size_t Array::lower_bound_int(int64_t) const noexcept`
///
/// # Safety
/// Needs an attached array.
pub unsafe extern "C" fn lower_bound_int(this: *const u8, value: i64) -> usize {
    // SAFETY: nothing modifies the array during the call.
    unsafe { arr(this).elements() }.partition_point(|v| v < value)
}

/// `size_t Array::upper_bound_int(int64_t) const noexcept`
///
/// # Safety
/// Needs an attached array.
pub unsafe extern "C" fn upper_bound_int(this: *const u8, value: i64) -> usize {
    // SAFETY: nothing modifies the array during the call.
    unsafe { arr(this).elements() }.partition_point(|v| value >= v)
}

/// `size_t Array::find_first(int64_t value, size_t start, size_t end) const`
/// → `find_first<Equal>`
///
/// # Safety
/// Needs an attached array. `end` must be at most its size, or `NOT_FOUND`.
pub unsafe extern "C" fn find_first(this: *const u8, value: i64, start: usize, end: usize) -> usize {
    // SAFETY: nothing modifies the array during the call.
    let elements = unsafe { arr(this).elements() };
    let end = if end == NOT_FOUND { elements.len() } else { end };
    elements.find_first(value, start..end).unwrap_or(NOT_FOUND)
}

/// `void Array::_mem_usage(size_t&) const noexcept`
///
/// # Safety
/// Needs an attached array whose refs, if it has any, are valid in its own
/// allocator, and a writable `mem`.
pub unsafe extern "C" fn mem_usage(this: *const u8, mem: *mut usize) {
    let a = arr(this);
    // SAFETY: nothing here modifies a node. Each local array stays in place while
    // its handle is used.
    unsafe {
        *mem += get_byte_size(this);
        if !a.has_refs() {
            return;
        }
        for r#ref in a.elements().iter().filter_map(as_ref) {
            let mut sub = stack_array(a.alloc_ptr());
            let s = sub.ptr();
            s.init_from_ref(r#ref);
            mem_usage(s.0, mem);
        }
    }
}

// --- QueryState ---------------------------------------------------------------

/// `realm::QueryStateBase`, the start of every query state.
#[repr(C)]
struct QueryStateBaseRepr {
    vptr: *const u8,
    m_minmax_key: i64,
    m_key_offset: u64,
    /// `ArrayUnsigned*`, or null.
    m_key_values: *const u8,
    m_match_count: usize,
    m_limit: usize,
    m_source_column: *mut u8,
}

/// `realm::QueryStateFindAll<T>`, with `T& m_keys`.
#[repr(C)]
struct QueryStateFindAllRepr<T> {
    base: QueryStateBaseRepr,
    m_keys: *mut T,
}

const _: () = {
    assert!(size_of::<QueryStateBaseRepr>() == L::QueryStateCount_SIZE);
    assert!(offset_of!(QueryStateBaseRepr, m_minmax_key) == L::QueryStateFindFirst_m_minmax_key);
    assert!(offset_of!(QueryStateBaseRepr, m_key_offset) == L::QueryStateFindFirst_m_key_offset);
    assert!(offset_of!(QueryStateBaseRepr, m_key_values) == L::QueryStateFindFirst_m_key_values);
    assert!(offset_of!(QueryStateBaseRepr, m_match_count) == L::QueryStateFindFirst_m_match_count);
    assert!(offset_of!(QueryStateBaseRepr, m_limit) == L::QueryStateFindFirst_m_limit);
    assert!(offset_of!(QueryStateBaseRepr, m_source_column) == L::QueryStateFindFirst_m_source_column);
    assert!(size_of::<QueryStateFindAllRepr<u8>>() == L::QueryStateFindAllVec_SIZE);
    assert!(offset_of!(QueryStateFindAllRepr<StdVec<i64>>, m_keys) == L::QueryStateFindAllVec_m_keys);
    assert!(offset_of!(QueryStateFindAllRepr<u8>, m_keys) == L::QueryStateFindAllCol_m_keys);
};

/// Runs `f` with a `QueryStateFindAll<std::vector<ObjKey>>` that adds up to `limit` keys to `keys`.
///
/// # Safety
/// `vtable` must be the address point of the vtable of that class. `f` may use the state only as one, and
/// nothing else uses the vector meanwhile.
pub(crate) unsafe fn with_find_all_state<R>(
    vtable: *const u8,
    limit: usize,
    keys: *mut StdVec<i64>,
    f: impl FnOnce(*mut u8) -> R,
) -> R {
    let mut state = QueryStateFindAllRepr::<StdVec<i64>> {
        base: QueryStateBaseRepr {
            vptr: vtable,
            m_minmax_key: -1,
            m_key_offset: 0,
            m_key_values: core::ptr::null(),
            m_match_count: 0,
            m_limit: limit,
            m_source_column: core::ptr::null_mut(),
        },
        m_keys: keys,
    };
    f((&raw mut state).cast()) // Throws
}

impl QueryStateBaseRepr {
    /// Count a match. Returns whether the state wants more.
    #[inline]
    fn bump(&mut self) -> bool {
        self.m_match_count += 1;
        self.m_limit > self.m_match_count
    }

    /// The key of the object in row `index`.
    ///
    /// # Safety
    /// `m_key_values` must be null or an attached `ArrayUnsigned` with more than
    /// `index` elements.
    #[inline]
    unsafe fn key(&self, index: usize) -> i64 {
        let base = if self.m_key_values.is_null() {
            index as u64
        } else {
            // SAFETY: the caller guarantees the key array.
            unsafe { crate::array_unsigned::get(self.m_key_values.cast_mut(), index) }
        };
        base.wrapping_add(self.m_key_offset) as i64
    }
}

/// `void QueryStateBase::dyncast()`
#[export_name = "_ZN5realm14QueryStateBase7dyncastEv"]
pub extern "C" fn query_state_base_dyncast(_this: *mut u8) {}

/// `virtual bool QueryStateBase::match_pattern(size_t, uint64_t) { return false; }`
/// (COMDAT; array.o is the first archive member that offers it).
#[export_name = "_ZN5realm14QueryStateBase13match_patternEmm"]
pub extern "C" fn query_state_base_match_pattern(_this: *mut u8, _i: usize, _p: u64) -> bool {
    false
}

/// `bool QueryStateCount::match(size_t) noexcept` (and the `Mixed` overload,
/// whose by-value `Mixed` is on the stack and unused)
///
/// # Safety
/// `this` must be a live `QueryStateCount` that nothing else is using.
pub unsafe extern "C" fn query_state_count_match(this: *mut u8, _index: usize) -> bool {
    // SAFETY: a `QueryStateCount` is exactly a `QueryStateBaseRepr`.
    unsafe { &mut *this.cast::<QueryStateBaseRepr>() }.bump()
}
/// # Safety
/// As for [`query_state_count_match`].
pub unsafe extern "C" fn query_state_count_match_mixed(this: *mut u8, index: usize) -> bool {
    // SAFETY: same contract.
    unsafe { query_state_count_match(this, index) }
}

/// `bool QueryStateFindAll<std::vector<ObjKey>>::match(size_t) noexcept`
///
/// # Safety
/// `this` must be a live `QueryStateFindAll<std::vector<ObjKey>>` that nothing
/// else is using, and `index` a row its key array covers.
pub unsafe extern "C" fn query_state_find_all_vec_match(this: *mut u8, index: usize) -> bool {
    // SAFETY: same contract; `m_keys` is a C++ reference to a live vector.
    unsafe {
        let state = &mut *this.cast::<QueryStateFindAllRepr<StdVec<i64>>>();
        let go_on = state.base.bump();
        (*state.m_keys).push(state.base.key(index));
        go_on
    }
}
/// # Safety
/// As for [`query_state_find_all_vec_match`].
pub unsafe extern "C" fn query_state_find_all_vec_match_mixed(this: *mut u8, index: usize) -> bool {
    // SAFETY: same contract.
    unsafe { query_state_find_all_vec_match(this, index) }
}

/// The destructors of a `QueryStateCount`: trivial; D0 deletes.
pub extern "C" fn query_state_count_d1(_this: *mut u8) {}
/// # Safety
/// `this` must come from `new QueryStateCount`; nothing may use it afterwards.
pub unsafe extern "C" fn query_state_count_d0(this: *mut u8) {
    // SAFETY: the object has this size, and the caller gives it up.
    unsafe { operator_delete(this, L::QueryStateCount_SIZE) }
}

pub(crate) mod rtti {
    pub use crate::abi::vtable::Slot;

    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
        static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    }

    macro_rules! f {
        ($e:expr) => {
            Slot($e as *const u8)
        };
    }
    const NULL: Slot = Slot(core::ptr::null());

    pub static TS_QUERY_STATE_BASE: [u8; 25] = *b"N5realm14QueryStateBaseE\0";
    pub static TS_QUERY_STATE_COUNT: [u8; 26] = *b"N5realm15QueryStateCountE\0";

    #[export_name = "_ZTIN5realm14QueryStateBaseE"]
    pub static TI_QUERY_STATE_BASE: [Slot; 2] = [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_QUERY_STATE_BASE.as_ptr()),
    ];
    pub static TI_QUERY_STATE_COUNT: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_QUERY_STATE_COUNT.as_ptr()),
        Slot(TI_QUERY_STATE_BASE.as_ptr().cast()),
    ];

    // Slots: D1, D0, match(size_t, Mixed), match(size_t), match_pattern,
    // dyncast. The abstract base's destructor slots are zero in the C++ too.
    pub static QUERY_STATE_COUNT_VTABLE: [Slot; 8] = [
        NULL,
        Slot(TI_QUERY_STATE_COUNT.as_ptr().cast()),
        f!(super::query_state_count_d1),
        f!(super::query_state_count_d0),
        f!(super::query_state_count_match_mixed),
        f!(super::query_state_count_match),
        f!(super::query_state_base_match_pattern),
        f!(super::query_state_base_dyncast),
    ];

    const _: () = {
        assert!(crate::abi::layout::QueryStateBase_match_mixed_VSLOT == 16);
        assert!(crate::abi::layout::QueryStateBase_match_VSLOT == 24);
    };
}
