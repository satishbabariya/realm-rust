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

use crate::abi::array::{get_data_from_header, ArrayPtr, MemRef, HEADER_SIZE};
use crate::abi::layout as L;

extern "C-unwind" {
    #[link_name = "_ZN5realm10LogicErrorC1ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn logic_error_ctor(this: *mut u8, code: i32, len: usize, ptr: *const u8);
    #[link_name = "__cxa_throw"]
    fn cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}
extern "C" {
    #[link_name = "__cxa_allocate_exception"]
    fn cxa_allocate_exception(size: usize) -> *mut u8;
    #[link_name = "_ZTIN5realm10LogicErrorE"]
    static TYPEINFO_LOGIC_ERROR: u8;
    #[link_name = "_ZN5realm10LogicErrorD1Ev"]
    fn logic_error_dtor(this: *mut u8);
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn abort() -> !;
}

const READ_TXN_MSG: &[u8] = b"Trying to modify database while in read transaction";

/// `throw realm::LogicError(ErrorCodes::WrongTransactionState, "Trying to
/// modify database while in read transaction")`, as the inline
/// `Allocator::alloc` / `realloc_` do. With `panic = "abort"` the unwind
/// aborts when it reaches a Rust frame; no trace writes in a read transaction.
#[cold]
unsafe fn throw_wrong_transaction_state() -> ! {
    let e = cxa_allocate_exception(L::LogicError_SIZE);
    logic_error_ctor(e, L::ErrorCodes_WrongTransactionState, READ_TXN_MSG.len(), READ_TXN_MSG.as_ptr());
    cxa_throw(e, &raw const TYPEINFO_LOGIC_ERROR, logic_error_dtor)
}

#[inline]
unsafe fn alloc_is_read_only(alloc: *const u8) -> bool {
    *alloc.add(L::Allocator_m_is_read_only) != 0
}

#[inline]
unsafe fn vslot(alloc: *const u8, slot: usize) -> *const u8 {
    let vptr = *(alloc as *const *const u8);
    *(vptr.add(slot) as *const *const u8)
}

/// `MemRef Allocator::alloc(size_t)` (inline).
#[inline]
pub(crate) unsafe fn allocator_alloc(alloc: *const u8, size: usize) -> MemRef {
    if alloc_is_read_only(alloc) {
        throw_wrong_transaction_state();
    }
    let f: unsafe extern "C-unwind" fn(*const u8, usize) -> MemRef =
        core::mem::transmute(vslot(alloc, L::Allocator_do_alloc_VSLOT));
    f(alloc, size)
}

/// `MemRef Allocator::realloc_(ref_type, const char*, size_t, size_t)` (inline).
#[inline]
unsafe fn allocator_realloc(alloc: *const u8, r#ref: usize, addr: *mut u8, old: usize, new: usize) -> MemRef {
    if alloc_is_read_only(alloc) {
        throw_wrong_transaction_state();
    }
    let f: unsafe extern "C-unwind" fn(*const u8, usize, *mut u8, usize, usize) -> MemRef =
        core::mem::transmute(vslot(alloc, L::Allocator_do_realloc_VSLOT));
    f(alloc, r#ref, addr, old, new)
}

// --- NodeHeader inline helpers --------------------------------------------

#[inline]
pub(crate) unsafe fn get_wtype_from_header(h: *const u8) -> i32 {
    ((*h.add(4) as i32) & 0x18) >> 3
}
#[inline]
pub(crate) unsafe fn get_width_from_header(h: *const u8) -> usize {
    ((1u32 << ((*h.add(4) as u32) & 0x07)) >> 1) as usize
}
#[inline]
pub(crate) unsafe fn get_capacity_from_header(h: *const u8) -> usize {
    ((*h as usize) << 19) + ((*h.add(1) as usize) << 11) + ((*h.add(2) as usize) << 3)
}
#[inline]
pub(crate) unsafe fn set_capacity_in_header(value: usize, h: *mut u8) {
    *h = ((value >> 19) & 0xFF) as u8;
    *h.add(1) = ((value >> 11) & 0xFF) as u8;
    *h.add(2) = ((value >> 3) & 0xFF) as u8;
}
#[inline]
pub(crate) unsafe fn set_width_in_header(mut value: i32, h: *mut u8) {
    let mut w = 0;
    while value != 0 {
        w += 1;
        value >>= 1;
    }
    *h.add(4) = (((*h.add(4) as i32) & !0x7) | w) as u8;
}
#[inline]
pub(crate) unsafe fn set_size_in_header(value: usize, h: *mut u8) {
    *h.add(5) = ((value >> 16) & 0xFF) as u8;
    *h.add(6) = ((value >> 8) & 0xFF) as u8;
    *h.add(7) = (value & 0xFF) as u8;
}

/// `NodeHeader::calc_byte_size(WidthType, size_t, uint_least8_t)`
#[inline]
pub(crate) fn calc_byte_size(wtype: i32, size: usize, width: usize) -> usize {
    let num_bytes = if wtype == L::NodeHeader_wtype_Bits {
        (size * width + 7) >> 3
    } else if wtype == L::NodeHeader_wtype_Multiply {
        size * width
    } else if wtype == L::NodeHeader_wtype_Ignore {
        size
    } else {
        0
    };
    ((num_bytes + 7) & !7usize) + HEADER_SIZE
}

/// `Node::init_header(...)` (inline): zero the 8 bytes, then set each field.
#[inline]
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
    core::ptr::write_bytes(h, 0, HEADER_SIZE);
    let mut b4 = 0i32;
    b4 |= (is_inner_bptree_node as i32) << 7;
    b4 |= (has_refs as i32) << 6;
    b4 |= (context_flag as i32) << 5;
    b4 |= wtype << 3;
    *h.add(4) = b4 as u8;
    set_width_in_header(width, h);
    set_size_in_header(size, h);
    set_capacity_in_header(capacity, h);
}

// --- Node -----------------------------------------------------------------

/// `static MemRef Node::create_node(size_t size, Allocator&, bool context_flag,
/// Type, WidthType, int width)`
#[export_name = "_ZN5realm4Node11create_nodeEmRNS_9AllocatorEbNS_10NodeHeader4TypeENS3_9WidthTypeEi"]
pub unsafe extern "C-unwind" fn create_node(
    size: usize,
    alloc: *const u8,
    context_flag: bool,
    r#type: i32,
    wtype: i32,
    width: i32,
) -> MemRef {
    // `width` is passed as an int but calc_byte_size takes uint_least8_t.
    let byte_size_0 = calc_byte_size(wtype, size, (width as u8) as usize);
    let byte_size = byte_size_0.max(L::Node_initial_capacity);

    let mem = allocator_alloc(alloc, byte_size);
    init_header(
        mem.addr,
        r#type == NodeHeader_type_InnerBptreeNode,
        r#type != L::NodeHeader_type_Normal,
        context_flag,
        wtype,
        width,
        size,
        byte_size,
    );
    mem
}

#[allow(non_upper_case_globals)]
const NodeHeader_type_InnerBptreeNode: i32 = 1;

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

/// `size_t Node::calc_byte_len(...)` is virtual; `alloc` calls it through the
/// vtable, so a subclass override (none exist today) would be honoured.
#[inline]
unsafe fn v_calc_byte_len(this: *mut u8, num_items: usize, width: usize) -> usize {
    let vptr = *(this as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*const u8, usize, usize) -> usize =
        core::mem::transmute(*(vptr.add(16) as *const *const u8));
    f(this, num_items, width)
}

/// `void Node::alloc(size_t init_size, size_t new_width)`
#[export_name = "_ZN5realm4Node5allocEmm"]
pub unsafe extern "C-unwind" fn node_alloc(this: *mut u8, init_size: usize, new_width: usize) {
    let a = ArrayPtr(this);
    let needed_bytes = v_calc_byte_len(this, init_size, new_width);
    if init_size > L::max_array_size {
        // REALM_ASSERT_RELEASE(init_size <= max_array_size)
        abort();
    }

    if a.is_read_only() {
        node_do_copy_on_write(this, needed_bytes);
    }

    let mut header = a.header();
    let orig_capacity_bytes = get_capacity_from_header(header);
    let orig_width = get_width_from_header(header);

    if orig_capacity_bytes < needed_bytes {
        let mut new_capacity_bytes = orig_capacity_bytes.wrapping_mul(2);
        if new_capacity_bytes < orig_capacity_bytes {
            new_capacity_bytes = L::max_array_payload_aligned;
        }
        if new_capacity_bytes > L::max_array_payload_aligned {
            new_capacity_bytes = L::max_array_payload_aligned;
        }
        if new_capacity_bytes < needed_bytes {
            let rest = (!needed_bytes & 0x7) + 1;
            new_capacity_bytes = needed_bytes;
            if rest < 8 {
                new_capacity_bytes += rest;
            }
        }

        let mem = allocator_realloc(a.alloc_ptr(), a.r#ref(), header, orig_capacity_bytes, new_capacity_bytes);
        header = mem.addr;
        set_capacity_in_header(new_capacity_bytes, header);

        *this.add(L::Array_m_ref).cast::<usize>() = mem.r#ref;
        a.set_data_field(get_data_from_header(header));
        a.update_parent();
    }

    if new_width != orig_width {
        set_width_in_header(new_width as i32, header);
    }
    set_size_in_header(init_size, header);
    a.set_size_field(init_size);
}

/// `void Node::do_copy_on_write(size_t minimum_size)`
#[export_name = "_ZN5realm4Node16do_copy_on_writeEm"]
pub unsafe extern "C-unwind" fn node_do_copy_on_write(this: *mut u8, minimum_size: usize) {
    let a = ArrayPtr(this);
    let header = a.header();

    let array_size = calc_byte_size(get_wtype_from_header(header), a.size(), get_width_from_header(header));
    let mut new_size = array_size.max(minimum_size);
    new_size = (new_size + 0x7) & !0x7usize;
    new_size += 64;

    let alloc = a.alloc_ptr();
    let mref = allocator_alloc(alloc, new_size);
    core::ptr::copy(header, mref.addr, array_size);

    let old_ref = a.r#ref();
    *this.add(L::Array_m_ref).cast::<usize>() = mref.r#ref;
    a.set_data_field(get_data_from_header(mref.addr));
    set_capacity_in_header(new_size, mref.addr);

    a.update_parent();

    crate::abi::array::allocator_free(alloc, old_ref, header);
}

/// `Node::~Node()` D1/D2: trivial.
#[export_name = "_ZN5realm4NodeD1Ev"]
pub extern "C" fn node_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm4NodeD2Ev"]
pub extern "C" fn node_d2(_this: *mut u8) {}
/// `Node::~Node()` D0: `operator delete(this, sizeof(Node))`.
#[export_name = "_ZN5realm4NodeD0Ev"]
pub unsafe extern "C" fn node_d0(this: *mut u8) {
    operator_delete(this, L::Node_SIZE);
}

/// `ArrayPayload::~ArrayPayload()` D1/D2: trivial; D0 deletes 8 bytes.
#[export_name = "_ZN5realm12ArrayPayloadD1Ev"]
pub extern "C" fn array_payload_d1(_this: *mut u8) {}
#[export_name = "_ZN5realm12ArrayPayloadD2Ev"]
pub extern "C" fn array_payload_d2(_this: *mut u8) {}
#[export_name = "_ZN5realm12ArrayPayloadD0Ev"]
pub unsafe extern "C" fn array_payload_d0(this: *mut u8) {
    operator_delete(this, 8);
}

mod rtti {
    #[repr(transparent)]
    pub struct Slot(*const u8);
    unsafe impl Sync for Slot {}

    extern "C" {
        #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
        static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "__cxa_pure_virtual"]
        fn cxa_pure_virtual();
        #[link_name = "_ZNK5realm12ArrayPayload9need_specEv"]
        fn need_spec_();
        #[link_name = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm"]
        fn set_spec_();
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
