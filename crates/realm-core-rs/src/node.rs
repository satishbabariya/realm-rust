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

use crate::abi::array::{allocator_free, vtable_fn, ArrayPtr, MemRef, HEADER_SIZE};
use crate::abi::layout as L;
use crate::alloc::Allocator;
use crate::cxx::{operator_delete, PendingException};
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

/// `NodeHeader::get_width_from_header(const char*)`
///
/// # Safety
/// `h` must point to a readable node header.
#[inline]
pub(crate) unsafe fn get_width_from_header(h: *const u8) -> usize {
    // SAFETY: same contract.
    unsafe { &*h.cast::<Header>() }.width()
}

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
#[export_name = "_ZN5realm4Node11create_nodeEmRNS_9AllocatorEbNS_10NodeHeader4TypeENS3_9WidthTypeEi"]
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

/// `size_t Node::calc_byte_len(size_t num_items, size_t width) const`
#[export_name = "_ZNK5realm4Node13calc_byte_lenEmm"]
pub extern "C" fn calc_byte_len(_this: *const u8, num_items: usize, width: usize) -> usize {
    let bits = num_items.wrapping_mul(width);
    let bytes = bits.wrapping_add(7) / 8;
    bytes.wrapping_add(HEADER_SIZE)
}

/// `size_t Node::calc_item_count(size_t bytes, size_t width) const noexcept`
#[export_name = "_ZNK5realm4Node15calc_item_countEmm"]
pub extern "C" fn calc_item_count(_this: *const u8, bytes: usize, width: usize) -> usize {
    if width == 0 {
        return usize::MAX;
    }
    let bytes_data = bytes.wrapping_sub(HEADER_SIZE);
    bytes_data.wrapping_mul(8) / width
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

/// `void Node::alloc(size_t init_size, size_t new_width)`
///
/// # Safety
/// `this` must be an attached array. The slack in its node is not initialized.
#[export_name = "_ZN5realm4Node5allocEmm"]
pub unsafe extern "C-unwind" fn node_alloc(this: *mut u8, init_size: usize, new_width: usize) {
    type CalcByteLen = unsafe extern "C-unwind" fn(*const u8, usize, usize) -> usize;
    const CALC_BYTE_LEN_SLOT: usize = 16;
    let a = ArrayPtr(this);
    // SAFETY: slot 16 of a `Node` is `calc_byte_len`. A subclass override (none exist
    // today) would be honoured.
    let needed = unsafe { vtable_fn::<CalcByteLen>(this, CALC_BYTE_LEN_SLOT)(this, init_size, new_width) };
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
#[export_name = "_ZN5realm4Node16do_copy_on_writeEm"]
pub unsafe extern "C-unwind" fn node_do_copy_on_write(this: *mut u8, minimum_size: usize) {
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

/// `Node::~Node()` D1/D2: trivial.
#[export_name = "_ZN5realm4NodeD1Ev"]
pub extern "C" fn node_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm4NodeD2Ev"]
pub extern "C" fn node_d2(_this: *mut u8) {}

/// The deleting destructor.
///
/// # Safety
/// `this` must be a `Node` from `operator new` that is not used again.
#[export_name = "_ZN5realm4NodeD0Ev"]
pub unsafe extern "C" fn node_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, L::Node_SIZE) }
}

/// `ArrayPayload::~ArrayPayload()` D1/D2: trivial.
#[export_name = "_ZN5realm12ArrayPayloadD1Ev"]
pub extern "C" fn array_payload_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm12ArrayPayloadD2Ev"]
pub extern "C" fn array_payload_d2(_this: *mut u8) {}

/// The deleting destructor.
///
/// # Safety
/// `this` must be an `ArrayPayload`, which is one vptr, from `operator new` that is not
/// used again.
#[export_name = "_ZN5realm12ArrayPayloadD0Ev"]
pub unsafe extern "C" fn array_payload_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { operator_delete(this, 8) }
}

mod rtti {
    use crate::abi::vtable::Slot;

    use crate::query::arrays::{need_spec as need_spec_, set_spec as set_spec_};

    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
        static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "__cxa_pure_virtual"]
        fn cxa_pure_virtual();
    }

    macro_rules! f {
        ($e:expr) => {
            Slot($e as *const u8)
        };
    }
    const fn word0() -> Slot {
        Slot(core::ptr::null())
    }
    const PURE: Slot = Slot(cxa_pure_virtual as *const u8);

    #[export_name = "_ZTSN5realm10NodeHeaderE"]
    pub static TS_NODE_HEADER: [u8; 21] = *b"N5realm10NodeHeaderE\0";
    #[export_name = "_ZTSN5realm4NodeE"]
    pub static TS_NODE: [u8; 14] = *b"N5realm4NodeE\0";
    #[export_name = "_ZTSN5realm12ArrayPayloadE"]
    pub static TS_ARRAY_PAYLOAD: [u8; 23] = *b"N5realm12ArrayPayloadE\0";

    #[export_name = "_ZTIN5realm10NodeHeaderE"]
    pub static TI_NODE_HEADER: [Slot; 2] = [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_NODE_HEADER.as_ptr()),
    ];
    #[export_name = "_ZTIN5realm4NodeE"]
    pub static TI_NODE: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_NODE.as_ptr()),
        Slot(TI_NODE_HEADER.as_ptr().cast()),
    ];
    #[export_name = "_ZTIN5realm12ArrayPayloadE"]
    pub static TI_ARRAY_PAYLOAD: [Slot; 2] = [
        Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TS_ARRAY_PAYLOAD.as_ptr()),
    ];

    #[export_name = "_ZTVN5realm4NodeE"]
    pub static NODE_VTABLE: [Slot; 6] = [
        word0(),
        Slot(TI_NODE.as_ptr().cast()),
        f!(super::node_d1),
        f!(super::node_d0),
        f!(super::calc_byte_len),
        f!(super::calc_item_count),
    ];

    #[export_name = "_ZTVN5realm12ArrayPayloadE"]
    pub static ARRAY_PAYLOAD_VTABLE: [Slot; 9] = [
        word0(),
        Slot(TI_ARRAY_PAYLOAD.as_ptr().cast()),
        f!(super::array_payload_d1),
        f!(super::array_payload_d0),
        PURE,
        PURE,
        PURE,
        f!(need_spec_),
        f!(set_spec_),
    ];
}
