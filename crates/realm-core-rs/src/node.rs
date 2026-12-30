//! Port of `realm/node.cpp`: allocation of array nodes and copy-on-write.
//!
//! Every array in a `.realm` file goes through this unit when it is created
//! (`create_node`), grows or changes width (`Node::alloc`), or is first modified
//! in a write transaction (`do_copy_on_write`). The capacity it picks decides
//! how much space each node takes in the file, so the growth rule (double, cap
//! at `max_array_payload_aligned`, else exact size rounded to 8) and the
//! copy-on-write slack (+64 bytes) are format decisions.
//!
//! Also defined here: the vtables and RTTI of `Node`, `NodeHeader` and
//! `ArrayPayload`, and their destructors, which node.o was the only object to
//! emit.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::array::{allocator_free, ArrayPtr, MemRef, HEADER_SIZE};
use crate::abi::layout as L;
use crate::alloc::Allocator;
use crate::cxx::PendingException;
use crate::exceptions::logic_error_c1;
use crate::format::Header;

extern "C" {
    #[link_name = "_ZTIN5realm10LogicErrorE"]
    static TYPEINFO_LOGIC_ERROR: u8;
    #[link_name = "_ZN5realm10LogicErrorD1Ev"]
    fn logic_error_dtor(this: *mut u8);
}

/// `throw realm::LogicError(ErrorCodes::WrongTransactionState, "Trying to
/// modify database while in read transaction")`, as the inline
/// `Allocator::alloc` / `realloc_` do.
#[cold]
fn throw_wrong_transaction_state() -> ! {
    let msg = b"Trying to modify database while in read transaction";
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let e = PendingException::new(L::LogicError_SIZE);
        logic_error_c1(e.ptr(), L::ErrorCodes_WrongTransactionState, msg.len(), msg.as_ptr()); // Throws
        e.throw(&raw const TYPEINFO_LOGIC_ERROR, logic_error_dtor)
    }
}

/// `MemRef Allocator::alloc(size_t)` (inline).
///
/// # Safety
/// `alloc` must be a valid allocator.
#[inline]
pub(crate) unsafe fn allocator_alloc(alloc: *const u8, size: usize) -> MemRef {
    let alloc = alloc.cast::<Allocator>();
    // SAFETY: same contract.
    unsafe {
        if (*alloc).is_read_only() {
            throw_wrong_transaction_state();
        }
        ((*Allocator::methods(alloc)).do_alloc)(alloc.cast_mut().cast(), size) // Throws
    }
}

/// `MemRef Allocator::realloc_(ref_type, const char*, size_t, size_t)` (inline).
///
/// # Safety
/// `alloc` must be a valid allocator, and `ref` a node of `old` bytes that it allocated
/// at `addr`. Nothing may use the node at that address after this call.
#[inline]
unsafe fn allocator_realloc(alloc: *const u8, r#ref: usize, addr: *mut u8, old: usize, new: usize) -> MemRef {
    let alloc = alloc.cast::<Allocator>();
    // SAFETY: same contract.
    unsafe {
        if (*alloc).is_read_only() {
            throw_wrong_transaction_state();
        }
        ((*Allocator::methods(alloc)).do_realloc)(alloc.cast_mut().cast(), r#ref, addr, old, new) // Throws
    }
}

// --- NodeHeader inline helpers --------------------------------------------

/// `NodeHeader::get_capacity_from_header(const char*)`
///
/// # Safety
/// `h` must point to a readable node header.
#[inline]
pub(crate) unsafe fn get_capacity_from_header(h: *const u8) -> usize {
    // SAFETY: same contract.
    unsafe { &*h.cast::<Header>() }.capacity()
}

/// `NodeHeader::set_capacity_in_header(size_t, char*)`
///
/// # Safety
/// `h` must point to a node header that is writable and not in use elsewhere.
#[inline]
pub(crate) unsafe fn set_capacity_in_header(value: usize, h: *mut u8) {
    // SAFETY: same contract.
    unsafe { &mut *h.cast::<Header>() }.set_capacity(value);
}

/// `Node::init_header(...)` (inline).
///
/// # Safety
/// `h` must be writable for a node header.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn init_header(
    h: *mut u8,
    is_inner_bptree_node: bool,
    has_refs: bool,
    context_flag: bool,
    wtype: i32,
    width: i32,
    size: usize,
    capacity: usize,
) {
    let mut header = Header::new(wtype, width as usize);
    header.set_type_flags(is_inner_bptree_node, has_refs);
    header.set_context_flag(context_flag);
    header.set_size(size);
    header.set_capacity(capacity);
    // SAFETY: same contract. A header is bytes, so it has no alignment.
    unsafe { h.cast::<Header>().write(header) };
}

// --- Node -----------------------------------------------------------------

/// `static MemRef Node::create_node(size_t size, Allocator&, bool context_flag,
/// Type, WidthType, int width)`
///
/// # Safety
/// `alloc` must be a valid allocator.
pub unsafe extern "C-unwind" fn create_node(
    size: usize,
    alloc: *const u8,
    context_flag: u32,
    r#type: i32,
    wtype: i32,
    width: i32,
) -> MemRef {
    const TYPE_INNER_BPTREE_NODE: i32 = 1;
    // GCC leaves the upper bits of narrow argument registers undefined.
    let context_flag = context_flag as u8 != 0;
    let payload_len = Header::new(wtype, width as usize).payload_len(size, width as usize);
    let byte_size = (HEADER_SIZE + payload_len).max(L::Node_initial_capacity);
    let is_inner = r#type == TYPE_INNER_BPTREE_NODE;
    let has_refs = r#type != L::NodeHeader_type_Normal;
    // SAFETY: same contract. The new node has room for its header.
    unsafe {
        let mem = allocator_alloc(alloc, byte_size); // Throws
        init_header(mem.addr, is_inner, has_refs, context_flag, wtype, width, size, byte_size);
        mem
    }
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

/// `void Node::alloc(size_t init_size, size_t new_width)`, with room for at least `payload_len` bytes.
///
/// # Safety
/// `this` must be an attached array, and `payload_len` enough for the elements. The slack in its node
/// is not initialized.
pub(crate) unsafe fn node_alloc(this: *mut u8, payload_len: usize, init_size: usize, new_width: usize) {
    let a = ArrayPtr(this);
    let needed = HEADER_SIZE + payload_len;
    if init_size > L::max_array_size {
        // REALM_ASSERT_RELEASE(init_size <= max_array_size)
        std::process::abort();
    }

    // SAFETY: the array is attached. It is writable after the copy, so its header can
    // change and its node can be reallocated. The new node has a copy of the header.
    unsafe {
        if a.is_read_only() {
            node_do_copy_on_write(this, needed); // Throws
        }
        let capacity = get_capacity_from_header(a.header());
        if capacity < needed {
            let new_capacity = grown_capacity(capacity, needed);
            let mem = allocator_realloc(a.alloc_ptr(), a.r#ref(), a.header(), capacity, new_capacity); // Throws
            set_capacity_in_header(new_capacity, mem.addr);
            a.set_mem(mem);
            a.update_parent(); // Throws
        }
        let header = &mut *a.header().cast::<Header>();
        if new_width != header.width() {
            header.set_width(new_width);
        }
        header.set_size(init_size);
        a.set_size_field(init_size);
    }
}

/// `void Node::do_copy_on_write(size_t minimum_size)`
///
/// # Safety
/// `this` must be an attached array. Nothing else may use its node after this call.
pub unsafe fn node_do_copy_on_write(this: *mut u8, minimum_size: usize) {
    let a = ArrayPtr(this);
    // SAFETY: the array is attached. The new node is larger than what is copied to it.
    unsafe {
        let old = a.header();
        let header = &*old.cast::<Header>();
        let array_size = HEADER_SIZE + header.payload_len(a.size(), header.width());
        // A bit of slack, so that the next change may not have to reallocate.
        let new_size = array_size.max(minimum_size).next_multiple_of(8) + 64;

        let alloc = a.alloc_ptr();
        let mem = allocator_alloc(alloc, new_size); // Throws
        core::ptr::copy_nonoverlapping(old, mem.addr, array_size);
        set_capacity_in_header(new_size, mem.addr);

        let old_ref = a.r#ref();
        a.set_mem(mem);
        a.update_parent(); // Throws
        allocator_free(alloc, old_ref, old);
    }
}
