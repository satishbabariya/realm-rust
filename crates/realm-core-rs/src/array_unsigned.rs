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

use crate::abi::array::{node_alloc, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;

const M_WIDTH: usize = L::ArrayUnsigned_m_width;
const M_UBOUND: usize = L::ArrayUnsigned_m_ubound;
const _: () = assert!(L::ArrayUnsigned_SIZE == 64);
const _: () = assert!(M_WIDTH >= L::Node_SIZE - 8 && M_UBOUND >= L::Node_SIZE);
const NPOS: usize = usize::MAX;

extern "C-unwind" {
    /// `static MemRef Node::create_node(size_t size, Allocator&, bool context_flag,
    /// Type, WidthType, int width)`
    #[link_name = "_ZN5realm4Node11create_nodeEmRNS_9AllocatorEbNS_10NodeHeader4TypeENS3_9WidthTypeEi"]
    fn node_create_node(
        size: usize,
        alloc: *const u8,
        context_flag: bool,
        r#type: i32,
        wtype: i32,
        width: i32,
    ) -> MemRef;
}

#[derive(Clone, Copy)]
struct Au(*mut u8);

impl Au {
    #[inline]
    fn node(self) -> ArrayPtr {
        // Node's fields sit at the same offsets in Array and in ArrayUnsigned.
        ArrayPtr(self.0)
    }
    #[inline]
    unsafe fn width(self) -> u8 {
        *self.0.add(M_WIDTH)
    }
    #[inline]
    unsafe fn ubound(self) -> u64 {
        *(self.0.add(M_UBOUND) as *const u64)
    }
    #[inline]
    unsafe fn data(self) -> *mut u8 {
        self.node().data()
    }
    #[inline]
    unsafe fn size(self) -> usize {
        self.node().size()
    }

    /// Inline `alloc`: `Node::alloc` then `set_width(new_width)`.
    #[inline]
    unsafe fn alloc(self, init_size: usize, new_width: u8) {
        node_alloc(self.0, init_size, new_width as usize);
        set_width(self.0, new_width.into());
    }

    /// Inline `init_from_mem`: `Node::init_from_mem`, then the width from the header.
    #[inline]
    unsafe fn init_from_mem(self, mem: MemRef) {
        let header = mem.addr;
        *(self.0.add(L::Array_m_ref) as *mut usize) = mem.r#ref;
        *(self.0.add(L::Array_m_data) as *mut *mut u8) = header.add(crate::abi::array::HEADER_SIZE);
        self.node().set_size_field(crate::abi::array::get_size_from_header(header));
        set_width(self.0, get_width_from_header(header).into());
    }

    /// Inline `_set`: 8/16/32 store at that width. Any other width, sub-byte
    /// included, stores 64 bits.
    #[inline]
    unsafe fn set_at(self, ndx: usize, width: u8, value: u64) {
        let d = self.data();
        match width {
            8 => *d.add(ndx) = value as u8,
            16 => (d as *mut u16).add(ndx).write_unaligned(value as u16),
            32 => (d as *mut u32).add(ndx).write_unaligned(value as u32),
            _ => (d as *mut u64).add(ndx).write_unaligned(value),
        }
    }

    /// Inline `_get`: 8/16/32 read unsigned. Any other width goes through
    /// `get_direct(data, width, ndx)`, which is signed at 64 bits; the
    /// conversion to `uint64_t` keeps the bits.
    #[inline]
    unsafe fn get_at(self, ndx: usize, width: u8) -> u64 {
        let d = self.data();
        match width {
            8 => *d.add(ndx) as u64,
            16 => (d as *const u16).add(ndx).read_unaligned() as u64,
            32 => (d as *const u32).add(ndx).read_unaligned() as u64,
            w => get_direct(d, w, ndx) as u64,
        }
    }
}

/// `NodeHeader::get_width_from_header`
#[inline]
unsafe fn get_width_from_header(header: *const u8) -> u8 {
    ((1i32 << (*header.add(4) as i32 & 0x07)) >> 1) as u8
}

/// `NodeHeader::set_width_in_header(int, char*)`: log2 packed in 3 bits.
#[inline]
unsafe fn set_width_in_header(mut value: i32, header: *mut u8) {
    let mut w = 0i32;
    while value != 0 {
        w += 1;
        value >>= 1;
    }
    *header.add(4) = ((*header.add(4) as i32 & !0x7) | w) as u8;
}

/// `get_direct(const char*, size_t width, size_t ndx)` (array_direct.hpp).
#[inline]
unsafe fn get_direct(d: *const u8, width: u8, ndx: usize) -> i64 {
    match width {
        0 => 0,
        1 => ((*d.add(ndx >> 3) >> (ndx & 7)) & 0x01) as i64,
        2 => ((*d.add(ndx >> 2) >> ((ndx & 3) << 1)) & 0x03) as i64,
        4 => ((*d.add(ndx >> 1) >> ((ndx & 1) << 2)) & 0x0F) as i64,
        8 => *(d as *const i8).add(ndx) as i64,
        16 => (d as *const i16).add(ndx).read_unaligned() as i64,
        32 => (d as *const i32).add(ndx).read_unaligned() as i64,
        64 => (d as *const i64).add(ndx).read_unaligned(),
        // REALM_UNREACHABLE in a release build: no width other than these exists.
        _ => 0,
    }
}

/// Inline `bit_width`: unsigned, byte-granular, never below 8.
#[inline]
fn bit_width(value: u64) -> u8 {
    if value < 0x100 {
        8
    } else if value < 0x10000 {
        16
    } else if value < 0x1_0000_0000 {
        32
    } else {
        64
    }
}

/// `void ArrayUnsigned::set_width(uint8_t)`. `width == 0` shifts by 64, which
/// x86 `shr` masks to a shift of 0 (all ones). `wrapping_shr` mirrors that.
#[export_name = "_ZN5realm13ArrayUnsigned9set_widthEh"]
pub unsafe extern "C" fn set_width(this: *mut u8, width: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let width: u8 = width as u8;
    *(this.add(M_UBOUND) as *mut u64) = u64::MAX.wrapping_shr(64u32.wrapping_sub(width as u32));
    *this.add(M_WIDTH) = width;
}

/// `void ArrayUnsigned::create(size_t initial_size, uint64_t ubound_value)`
#[export_name = "_ZN5realm13ArrayUnsigned6createEmm"]
pub unsafe extern "C-unwind" fn create(this: *mut u8, initial_size: usize, ubound_value: u64) {
    let a = Au(this);
    let mem = node_create_node(
        initial_size,
        a.node().alloc_ptr(),
        false,
        L::NodeHeader_type_Normal,
        L::NodeHeader_wtype_Bits,
        bit_width(ubound_value) as i32,
    );
    a.init_from_mem(mem);
}

/// `void ArrayUnsigned::update_from_parent() noexcept`
#[export_name = "_ZN5realm13ArrayUnsigned18update_from_parentEv"]
pub unsafe extern "C" fn update_from_parent(this: *mut u8) {
    let a = Au(this);
    let r = a.node().get_ref_from_parent();
    // inline init_from_ref
    let header = translate(a.node().alloc_ptr(), r);
    a.init_from_mem(MemRef { addr: header, r#ref: r });
}

/// The `std::lower_bound` loop (libstdc++), over `T` elements compared as `u64`.
#[inline]
unsafe fn std_bound<T: Copy + Into<u64>>(arr: *const T, size: usize, value: u64, upper: bool) -> usize {
    let mut first = 0usize;
    let mut len = size;
    while len > 0 {
        let half = len >> 1;
        let mid = first + half;
        let v: u64 = arr.add(mid).read_unaligned().into();
        let go_right = if upper { !(value < v) } else { v < value };
        if go_right {
            first = mid + 1;
            len = len - half - 1;
        } else {
            len = half;
        }
    }
    first
}

/// `realm::lower_bound<width>` / `upper_bound<width>` (array_direct.hpp): signed
/// `int64_t` comparisons. The 3x unrolled loop is the (A) loop repeated, so it
/// is written once.
#[inline]
unsafe fn realm_bound(d: *const u8, width: u8, mut size: usize, value: i64, upper: bool) -> usize {
    let mut low = 0usize;
    while size > 0 {
        let half = size / 2;
        let other_half = size - half;
        let probe = low + half;
        let other_low = low + other_half;
        let v = get_direct(d, width, probe);
        size = half;
        let right = if upper { value >= v } else { v < value };
        low = if right { other_low } else { low };
    }
    low
}

unsafe fn bound(this: *mut u8, value: u64, upper: bool) -> usize {
    let a = Au(this);
    let d = a.data();
    let n = a.size();
    match a.width() {
        8 => std_bound(d as *const u8, n, value, upper),
        16 => std_bound(d as *const u16, n, value, upper),
        32 => std_bound(d as *const u32, n, value, upper),
        w @ (0 | 1 | 2 | 4) => realm_bound(d, w, n, value as i64, upper),
        w if w < 8 => {
            // REALM_UNREACHABLE (a no-op without assertions), then `return npos`.
            let _ = w;
            NPOS
        }
        _ => std_bound(d as *const u64, n, value, upper),
    }
}

/// `size_t ArrayUnsigned::lower_bound(uint64_t) const noexcept`
#[export_name = "_ZNK5realm13ArrayUnsigned11lower_boundEm"]
pub unsafe extern "C" fn lower_bound(this: *mut u8, value: u64) -> usize {
    bound(this, value, false)
}

/// `size_t ArrayUnsigned::upper_bound(uint64_t) const noexcept`
#[export_name = "_ZNK5realm13ArrayUnsigned11upper_boundEm"]
pub unsafe extern "C" fn upper_bound(this: *mut u8, value: u64) -> usize {
    bound(this, value, true)
}

/// `void ArrayUnsigned::insert(size_t ndx, uint64_t value)`
#[export_name = "_ZN5realm13ArrayUnsigned6insertEmm"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: u64) {
    let a = Au(this);
    let do_expand = value > a.ubound();
    let old_width = a.width();
    let new_width = if do_expand { bit_width(value) } else { old_width };
    let old_size = a.size();

    a.node().copy_on_write();
    a.alloc(a.size() + 1, new_width);

    if do_expand {
        let mut i = old_size;
        while i > ndx {
            i -= 1;
            let tmp = a.get_at(i, old_width);
            a.set_at(i + 1, new_width, tmp);
        }
    } else if ndx != a.size() {
        // `m_size` is already old_size + 1 here, so this branch always runs
        // (a zero-length move when appending).
        let w = (new_width >> 3) as usize;
        let src_begin = a.data().add(ndx * w);
        let src_end = a.data().add(old_size * w);
        // std::copy_backward of a trivially copyable range is a memmove.
        core::ptr::copy(src_begin, src_begin.add(w), src_end as usize - src_begin as usize);
    }

    a.set_at(ndx, new_width, value);

    if do_expand {
        let mut i = ndx;
        while i != 0 {
            i -= 1;
            let v = a.get_at(i, old_width);
            a.set_at(i, new_width, v);
        }
    }
}

/// `void ArrayUnsigned::erase(size_t ndx)`
#[export_name = "_ZN5realm13ArrayUnsigned5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let a = Au(this);
    a.node().copy_on_write();
    let w = (a.width() >> 3) as usize;
    let dst = a.data().add(ndx * w);
    let src = dst.add(w);
    let num_bytes = (a.size() - ndx - 1) * w;
    // std::copy_n of a trivially copyable range is a memmove.
    core::ptr::copy(src, dst, num_bytes);
    let n = a.size() - 1;
    a.node().set_size_field(n);
    a.node().set_header_size(n);
}

/// `uint64_t ArrayUnsigned::get(size_t) const`
#[export_name = "_ZNK5realm13ArrayUnsigned3getEm"]
pub unsafe extern "C" fn get(this: *mut u8, index: usize) -> u64 {
    let a = Au(this);
    a.get_at(index, a.width())
}

/// `void ArrayUnsigned::set(size_t ndx, uint64_t value)`
#[export_name = "_ZN5realm13ArrayUnsigned3setEmm"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: u64) {
    let a = Au(this);
    a.node().copy_on_write();
    if value > a.ubound() {
        let old_width = a.width();
        let new_width = bit_width(value);
        a.alloc(a.size(), new_width);
        let mut i = a.size();
        while i != 0 {
            i -= 1;
            let v = a.get_at(i, old_width);
            a.set_at(i, new_width, v);
        }
    }
    a.set_at(ndx, a.width(), value);
}

/// `void ArrayUnsigned::truncate(size_t ndx)`
#[export_name = "_ZN5realm13ArrayUnsigned8truncateEm"]
pub unsafe extern "C-unwind" fn truncate(this: *mut u8, ndx: usize) {
    let a = Au(this);
    a.node().set_size_field(ndx);
    a.node().copy_on_write();
    a.node().set_header_size(ndx);
    if ndx == 0 {
        set_width(this, 8);
        set_width_in_header(8, a.node().header());
    }
}

// --- Inline members used by other ported units (bplustree.rs) -------------------

/// Inline `ArrayUnsigned::init_from_ref(ref_type)`: translate, then the private
/// inline `init_from_mem` (Node fields + width from the header).
pub(crate) unsafe fn init_from_ref(this: *mut u8, r#ref: usize) {
    let header = translate(Au(this).node().alloc_ptr(), r#ref);
    Au(this).init_from_mem(MemRef { addr: header, r#ref });
}

/// Inline `ArrayUnsigned::add(uint64_t)` → `insert(m_size, value)`.
pub(crate) unsafe fn add(this: *mut u8, value: u64) {
    insert(this, Au(this).size(), value);
}

/// Inline `ArrayUnsigned::adjust(size_t begin, size_t end, int64_t diff)`:
/// `set(i, get(i) + diff)` for each index, nothing when `diff == 0`.
pub(crate) unsafe fn adjust_range(this: *mut u8, begin: usize, end: usize, diff: i64) {
    if diff != 0 {
        for i in begin..end {
            set(this, i, get(this, i).wrapping_add(diff as u64));
        }
    }
}

