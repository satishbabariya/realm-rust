//! `realm::Node` / `realm::Array` accessors over a raw C++ object, plus Rust
//! mirrors of the header-inline functions a ported unit's object code contained.
//!
//! Out-of-line C++ is called, never mirrored. Inline C++ has no symbol to call, so
//! it is mirrored here line for line, with the release-build behaviour
//! (`REALM_ENABLE_ASSERTIONS 0`: `REALM_ASSERT` compiles to nothing).

use super::layout as L;
use core::ptr;

/// Pointer to the `realm::Array` subobject of some C++ object.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct ArrayPtr(pub *mut u8);

/// `realm::MemRef` — two words, trivially copyable, passed in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemRef {
    pub addr: *mut u8,
    pub r#ref: usize,
}
const _: () = assert!(core::mem::size_of::<MemRef>() == L::MemRef_SIZE);

extern "C-unwind" {
    /// `void realm::Node::alloc(size_t init_size, size_t new_width)` — may throw.
    #[link_name = "_ZN5realm4Node5allocEmm"]
    fn node_alloc(this: *mut u8, init_size: usize, new_width: usize);
    /// `void realm::Node::do_copy_on_write(size_t minimum_size)` — may throw.
    #[link_name = "_ZN5realm4Node16do_copy_on_writeEm"]
    fn node_do_copy_on_write(this: *mut u8, minimum_size: usize);
    /// `void realm::Array::truncate(size_t)` — may throw.
    #[link_name = "_ZN5realm5Array8truncateEm"]
    fn array_truncate(this: *mut u8, new_size: usize);
}

extern "C" {
    /// `void realm::Array::update_width_cache_from_header() noexcept`
    #[link_name = "_ZN5realm5Array30update_width_cache_from_headerEv"]
    fn array_update_width_cache_from_header(this: *mut u8);
    /// `void realm::Array::init_from_mem(MemRef) noexcept`
    #[link_name = "_ZN5realm5Array13init_from_memENS_6MemRefE"]
    fn array_init_from_mem(this: *mut u8, mem: MemRef);
    /// `char* realm::Allocator::translate(ref_type) const noexcept` (inline; the
    /// out-of-line weak copy other TUs emit is what this binds to).
    #[link_name = "_ZNK5realm9Allocator9translateEm"]
    fn allocator_translate(this: *const u8, r#ref: usize) -> *mut u8;
}

/// `NodeHeader::header_size`
pub const HEADER_SIZE: usize = 8;

impl ArrayPtr {
    #[inline]
    unsafe fn field<T>(self, off: usize) -> *mut T {
        self.0.add(off).cast::<T>()
    }

    #[inline]
    pub unsafe fn data(self) -> *mut u8 {
        *self.field::<*mut u8>(L::Array_m_data)
    }
    #[inline]
    pub unsafe fn r#ref(self) -> usize {
        *self.field::<usize>(L::Array_m_ref)
    }
    #[inline]
    pub unsafe fn alloc_ptr(self) -> *const u8 {
        // `Allocator& m_alloc` — a reference member is a pointer in the layout.
        *self.field::<*const u8>(L::Array_m_alloc)
    }
    #[inline]
    pub unsafe fn size(self) -> usize {
        *self.field::<usize>(L::Array_m_size)
    }
    #[inline]
    pub unsafe fn set_size_field(self, v: usize) {
        *self.field::<usize>(L::Array_m_size) = v;
    }
    #[inline]
    pub unsafe fn width(self) -> u8 {
        *self.field::<u8>(L::Array_m_width)
    }
    #[inline]
    pub unsafe fn context_flag_field(self) -> bool {
        *self.field::<bool>(L::Array_m_context_flag)
    }

    /// `Node::get_header()`
    #[inline]
    pub unsafe fn header(self) -> *mut u8 {
        self.data().sub(HEADER_SIZE)
    }

    /// `Node::is_read_only()` → `Allocator::is_read_only(m_ref)`:
    /// `ref < m_baseline.load(relaxed)`.
    #[inline]
    pub unsafe fn is_read_only(self) -> bool {
        let baseline = &*self
            .alloc_ptr()
            .add(L::Allocator_m_baseline)
            .cast::<core::sync::atomic::AtomicUsize>();
        self.r#ref() < baseline.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// `Node::copy_on_write()` (REALM_ENABLE_MEMDEBUG is 0).
    #[inline]
    pub unsafe fn copy_on_write(self) {
        if self.is_read_only() {
            node_do_copy_on_write(self.0, 0);
        }
    }

    /// `NodeHeader::set_size_in_header` via `Node::set_header_size`.
    #[inline]
    pub unsafe fn set_header_size(self, value: usize) {
        let h = self.header();
        *h.add(5) = ((value >> 16) & 0xFF) as u8;
        *h.add(6) = ((value >> 8) & 0xFF) as u8;
        *h.add(7) = (value & 0xFF) as u8;
    }

    /// `Array::get_context_flag()`
    #[inline]
    pub unsafe fn get_context_flag(self) -> bool {
        self.context_flag_field()
    }

    /// `Array::set_context_flag(bool)`
    #[inline]
    pub unsafe fn set_context_flag(self, value: bool) {
        if self.context_flag_field() != value {
            self.copy_on_write();
            *self.field::<bool>(L::Array_m_context_flag) = value;
            // NodeHeader::set_context_flag_in_header
            let h = self.header();
            *h.add(4) = ((*h.add(4) as i32 & !0x20) | ((value as i32) << 5)) as u8;
        }
    }

    /// `Array::alloc(size_t, size_t)` (inline): `Node::alloc` then refresh the
    /// width cache.
    #[inline]
    pub unsafe fn alloc(self, init_size: usize, new_width: usize) {
        node_alloc(self.0, init_size, new_width);
        array_update_width_cache_from_header(self.0);
    }

    /// `Array::truncate(size_t)`
    #[inline]
    pub unsafe fn truncate(self, new_size: usize) {
        array_truncate(self.0, new_size);
    }

    /// `Array::init_from_ref(ref_type)` (inline).
    #[inline]
    pub unsafe fn init_from_ref(self, r#ref: usize) {
        let header = allocator_translate(self.alloc_ptr(), r#ref);
        array_init_from_mem(self.0, MemRef { addr: header, r#ref });
    }
}

/// `memmove`, spelled so the call sites read like the C++.
#[inline]
pub unsafe fn memmove(dst: *mut u8, src: *const u8, n: usize) {
    ptr::copy(src, dst, n);
}
