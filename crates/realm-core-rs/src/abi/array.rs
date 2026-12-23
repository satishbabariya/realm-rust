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
    /// `static MemRef realm::Array::create(Type, bool context_flag, WidthType,
    /// size_t size, int_fast64_t value, Allocator&)` — may throw.
    #[link_name = "_ZN5realm5Array6createENS_10NodeHeader4TypeEbNS1_9WidthTypeEmlRNS_9AllocatorE"]
    fn array_create_static(
        r#type: i32,
        context_flag: bool,
        wtype: i32,
        size: usize,
        value: i64,
        alloc: *const u8,
    ) -> MemRef;
    /// `void realm::Array::insert(size_t, int_fast64_t)` — may throw.
    #[link_name = "_ZN5realm5Array6insertEml"]
    fn array_insert(this: *mut u8, ndx: usize, value: i64);
    /// `void realm::Node::alloc(size_t init_size, size_t new_width)` — may throw.
    #[link_name = "_ZN5realm4Node5allocEmm"]
    pub(crate) fn node_alloc(this: *mut u8, init_size: usize, new_width: usize);
    /// `void realm::Node::do_copy_on_write(size_t minimum_size)` — may throw.
    #[link_name = "_ZN5realm4Node16do_copy_on_writeEm"]
    fn node_do_copy_on_write(this: *mut u8, minimum_size: usize);
    /// `void realm::Array::truncate(size_t)` — may throw.
    #[link_name = "_ZN5realm5Array8truncateEm"]
    fn array_truncate(this: *mut u8, new_size: usize);
    /// `void realm::Array::set(size_t, int64_t)` — may throw.
    #[link_name = "_ZN5realm5Array3setEml"]
    fn array_set(this: *mut u8, ndx: usize, value: i64);
    /// `void realm::Array::set_as_ref(size_t, ref_type)` — may throw.
    #[link_name = "_ZN5realm5Array10set_as_refEmm"]
    fn array_set_as_ref(this: *mut u8, ndx: usize, r#ref: usize);
    /// `void realm::Array::move(size_t begin, size_t end, size_t dest_begin)` — may throw.
    #[link_name = "_ZN5realm5Array4moveEmmm"]
    fn array_move(this: *mut u8, begin: usize, end: usize, dest_begin: usize);
    /// `void realm::Array::truncate_and_destroy_children(size_t)` — may throw.
    #[link_name = "_ZN5realm5Array29truncate_and_destroy_childrenEm"]
    fn array_truncate_and_destroy_children(this: *mut u8, new_size: usize);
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
    /// `size_t realm::Array::blob_size() const noexcept`
    #[link_name = "_ZNK5realm5Array9blob_sizeEv"]
    fn array_blob_size(this: *const u8) -> usize;
    /// `void realm::Array::destroy_children(size_t offset) noexcept`
    #[link_name = "_ZN5realm5Array16destroy_childrenEm"]
    fn array_destroy_children(this: *mut u8, offset: usize);
    /// `size_t realm::Array::find_first(int64_t, size_t, size_t) const`
    #[link_name = "_ZNK5realm5Array10find_firstElmm"]
    fn array_find_first(this: *const u8, value: i64, begin: usize, end: usize) -> usize;
}

/// `NodeHeader::get_hasrefs_from_header`
#[inline]
pub unsafe fn get_hasrefs_from_header(header: *const u8) -> bool {
    (*header.add(4) & 0x40) != 0
}

/// `static void Node::destroy(ref_type, Allocator&) noexcept` (inline):
/// `alloc.free_(MemRef(ref, alloc))`.
#[inline]
pub unsafe fn destroy_ref(r#ref: usize, alloc: *const u8) {
    let addr = translate(alloc, r#ref);
    allocator_free(alloc, r#ref, addr);
}

/// `static void Array::destroy_deep(ref_type, Allocator&) noexcept` (inline).
#[inline]
pub unsafe fn destroy_deep_ref(r#ref: usize, alloc: *const u8) {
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

extern "C" {
    #[link_name = "_ZTVN5realm5ArrayE"]
    pub(crate) static ARRAY_VTABLE: [*const u8; 0];
}

/// `Array a(alloc);` on the Rust stack, with `vtable for Array` address points
/// measured by the layout probe.
#[inline]
pub unsafe fn stack_array(alloc: *const u8) -> StackArray {
    let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
    StackArray::new(vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc)
}

/// `char* Allocator::translate(ref_type) const noexcept`
#[inline]
pub unsafe fn translate(alloc: *const u8, r#ref: usize) -> *mut u8 {
    allocator_translate(alloc, r#ref)
}

/// `NodeHeader::get_size_from_header`
#[inline]
pub unsafe fn get_size_from_header(header: *const u8) -> usize {
    ((*header.add(5) as usize) << 16) + ((*header.add(6) as usize) << 8) + *header.add(7) as usize
}

/// `NodeHeader::get_data_from_header`
#[inline]
pub unsafe fn get_data_from_header(header: *mut u8) -> *mut u8 {
    header.add(HEADER_SIZE)
}

/// `void Allocator::free_(ref_type, const char*) noexcept` (inline): a virtual
/// call to `do_free`, slot measured by the layout probe.
#[inline]
pub unsafe fn allocator_free(alloc: *const u8, r#ref: usize, addr: *mut u8) {
    let vptr = *(alloc as *const *const u8);
    let f: unsafe extern "C" fn(*const u8, usize, *mut u8) =
        core::mem::transmute(*(vptr.add(L::Allocator_do_free_VSLOT) as *const *const u8));
    f(alloc, r#ref, addr)
}

/// `static MemRef Array::create(Type, bool, WidthType, size_t, int_fast64_t, Allocator&)`
#[inline]
pub unsafe fn create_static(
    r#type: i32,
    context_flag: bool,
    wtype: i32,
    size: usize,
    value: i64,
    alloc: *const u8,
) -> MemRef {
    array_create_static(r#type, context_flag, wtype, size, value, alloc)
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

    #[inline]
    pub unsafe fn has_refs(self) -> bool {
        *self.field::<bool>(L::Array_m_has_refs)
    }
    #[inline]
    pub unsafe fn set_data_field(self, v: *mut u8) {
        *self.field::<*mut u8>(L::Array_m_data) = v;
    }

    /// `Node::is_attached()`
    #[inline]
    pub unsafe fn is_attached(self) -> bool {
        !self.data().is_null()
    }

    /// `Node::set_parent(ArrayParent*, size_t)` — note the parent is an
    /// `ArrayParent*`, i.e. already adjusted to that subobject.
    #[inline]
    pub unsafe fn set_parent(self, parent: *mut u8, ndx_in_parent: usize) {
        *self.field::<*mut u8>(L::Array_m_parent) = parent;
        *self.field::<u32>(L::Array_m_ndx_in_parent) = ndx_in_parent as u32;
    }

    /// `this` as an `ArrayParent*` (for `set_parent(this, ...)` from inside Array).
    #[inline]
    pub unsafe fn as_array_parent(self) -> *mut u8 {
        self.0.add(L::Array_ARRAYPARENT_BASE)
    }

    /// `int64_t Array::get(size_t) const noexcept` — `(this->*m_getter)(ndx)`.
    /// `m_getter` is an Itanium pointer-to-member-function `{ptr, adj}`; odd `ptr`
    /// means virtual (vtable byte offset + 1).
    #[inline]
    pub unsafe fn get(self, ndx: usize) -> i64 {
        let ptr = *self.field::<usize>(L::Array_m_getter);
        let adj = *self.field::<isize>(L::Array_m_getter + 8);
        let obj = self.0.offset(adj);
        let f: unsafe extern "C" fn(*mut u8, usize) -> i64 = if ptr & 1 != 0 {
            let vptr = *(obj as *const *const u8);
            core::mem::transmute(*(vptr.add(ptr - 1) as *const *const u8))
        } else {
            core::mem::transmute(ptr)
        };
        f(obj, ndx)
    }

    /// `ref_type Array::get_as_ref(size_t) const noexcept` (`to_ref` is a cast).
    #[inline]
    pub unsafe fn get_as_ref(self, ndx: usize) -> usize {
        self.get(ndx) as usize
    }

    /// `void Array::set(size_t, int64_t)` (out of line).
    #[inline]
    pub unsafe fn set(self, ndx: usize, value: i64) {
        array_set(self.0, ndx, value);
    }

    /// `void Array::set_as_ref(size_t, ref_type)` (out of line).
    #[inline]
    pub unsafe fn set_as_ref(self, ndx: usize, r#ref: usize) {
        array_set_as_ref(self.0, ndx, r#ref);
    }

    /// `void Array::insert(size_t, int_fast64_t)` (out of line).
    #[inline]
    pub unsafe fn insert(self, ndx: usize, value: i64) {
        array_insert(self.0, ndx, value);
    }

    /// `Node::get_ref_from_parent()` (inline): a virtual call to
    /// `ArrayParent::get_child_ref(m_ndx_in_parent)`, slot measured by the probe.
    #[inline]
    pub unsafe fn get_ref_from_parent(self) -> usize {
        let parent = *self.field::<*const u8>(L::Array_m_parent);
        let ndx = *self.field::<u32>(L::Array_m_ndx_in_parent) as usize;
        let vptr = *(parent as *const *const u8);
        let f: unsafe extern "C" fn(*const u8, usize) -> usize =
            core::mem::transmute(*(vptr.add(L::ArrayParent_get_child_ref_VSLOT) as *const *const u8));
        f(parent, ndx)
    }

    /// `Array::init_from_parent()` (inline) → `init_from_ref(get_ref_from_parent())`.
    #[inline]
    pub unsafe fn init_from_parent(self) {
        let r = self.get_ref_from_parent();
        self.init_from_ref(r);
    }

    /// `void Array::add(int_fast64_t)` → `insert(m_size, value)`.
    #[inline]
    pub unsafe fn add(self, value: i64) {
        array_insert(self.0, self.size(), value);
    }

    /// `size_t Array::blob_size() const noexcept`
    #[inline]
    pub unsafe fn blob_size(self) -> usize {
        array_blob_size(self.0)
    }

    /// `void Array::init_from_mem(MemRef) noexcept`
    #[inline]
    pub unsafe fn init_from_mem(self, mem: MemRef) {
        array_init_from_mem(self.0, mem);
    }

    /// `void Array::create(Type, bool context_flag, size_t length = 0, int_fast64_t
    /// value = 0)` (inline) → `create_array` → `Array::create(..., wtype_Bits, ...)`.
    #[inline]
    pub unsafe fn create(self, r#type: i32, context_flag: bool) {
        let mem = create_static(r#type, context_flag, L::NodeHeader_wtype_Bits, 0, 0, self.alloc_ptr());
        self.init_from_mem(mem);
    }

    /// `void Array::create(Type, bool context_flag, size_t length, int_fast64_t
    /// value)` (inline) with explicit length and fill value.
    #[inline]
    pub unsafe fn create_sized(self, r#type: i32, context_flag: bool, length: usize, value: i64) {
        let mem = create_static(r#type, context_flag, L::NodeHeader_wtype_Bits, length, value, self.alloc_ptr());
        self.init_from_mem(mem);
    }

    /// `Node::detach()`
    #[inline]
    pub unsafe fn detach(self) {
        self.set_data_field(core::ptr::null_mut());
    }

    /// `Node::destroy() noexcept` (inline): free only this node.
    #[inline]
    pub unsafe fn destroy(self) {
        if !self.is_attached() {
            return;
        }
        let header = self.header();
        allocator_free(self.alloc_ptr(), self.r#ref(), header);
        self.set_data_field(core::ptr::null_mut());
    }

    /// `Node::update_parent()` (inline): a virtual call to
    /// `ArrayParent::update_child_ref`, slot measured by the probe.
    #[inline]
    pub unsafe fn update_parent(self) {
        let parent = *self.field::<*mut u8>(L::Array_m_parent);
        if !parent.is_null() {
            let ndx = *self.field::<u32>(L::Array_m_ndx_in_parent) as usize;
            let vptr = *(parent as *const *const u8);
            let f: unsafe extern "C-unwind" fn(*mut u8, usize, usize) =
                core::mem::transmute(*(vptr.add(L::ArrayParent_update_child_ref_VSLOT) as *const *const u8));
            f(parent, ndx, self.r#ref());
        } else {
            *self.field::<bool>(L::Array_m_missing_parent_update) = true;
        }
    }

    /// `void Array::erase(size_t)` (inline).
    #[inline]
    pub unsafe fn erase(self, ndx: usize) {
        array_move(self.0, ndx + 1, self.size(), ndx);
        self.set_size_field(self.size() - 1);
        self.set_header_size(self.size());
    }

    /// `void Array::erase(size_t begin, size_t end)` (inline).
    #[inline]
    pub unsafe fn erase_range(self, begin: usize, end: usize) {
        if begin != end {
            array_move(self.0, end, self.size(), begin);
            self.set_size_field(self.size() - (end - begin));
            self.set_header_size(self.size());
        }
    }

    /// `size_t Array::find_first(int64_t value, size_t begin, size_t end) const`
    #[inline]
    pub unsafe fn find_first(self, value: i64, begin: usize, end: usize) -> usize {
        array_find_first(self.0, value, begin, end)
    }

    /// `void Array::destroy_deep() noexcept` (inline).
    #[inline]
    pub unsafe fn destroy_deep(self) {
        if !self.is_attached() {
            return;
        }
        if self.has_refs() {
            array_destroy_children(self.0, 0);
        }
        let header = self.header();
        allocator_free(self.alloc_ptr(), self.r#ref(), header);
        self.set_data_field(core::ptr::null_mut());
    }

    /// `void Array::truncate_and_destroy_children(size_t)`
    #[inline]
    pub unsafe fn truncate_and_destroy_children(self, new_size: usize) {
        array_truncate_and_destroy_children(self.0, new_size);
    }

    /// `Node::get_parent()`
    #[inline]
    pub unsafe fn parent(self) -> *mut u8 {
        *self.field::<*mut u8>(L::Array_m_parent)
    }

    /// `Node::get_ndx_in_parent()`
    #[inline]
    pub unsafe fn ndx_in_parent(self) -> usize {
        *self.field::<u32>(L::Array_m_ndx_in_parent) as usize
    }

    /// `Node::get_mem()` → `MemRef(get_header_from_data(m_data), m_ref, m_alloc)`
    #[inline]
    pub unsafe fn get_mem(self) -> MemRef {
        MemRef { addr: self.header(), r#ref: self.r#ref() }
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

/// A C++ `Array`-derived accessor constructed on the Rust stack, as
/// `ArrayBlob blob(m_alloc);` / `Array a(m_alloc);` do in C++.
///
/// The inline constructors (`Node(Allocator&)`, `Array(Allocator&)`) set the two
/// vptrs, `m_alloc`, and the default member initialisers; everything else is
/// left indeterminate in C++ and zero here. The destructors are empty and are
/// not mirrored. `vtable` is the class's `_ZTV` symbol; its address points are
/// +16 (Node) and +16+8*(slots before the ArrayParent group) — passed in.
#[repr(C, align(8))]
pub struct StackArray {
    buf: [u8; L::Array_SIZE],
}

impl StackArray {
    pub unsafe fn new(primary_vptr: *const u8, parent_vptr: *const u8, alloc: *const u8) -> Self {
        let mut s = StackArray { buf: [0; L::Array_SIZE] };
        let p = s.buf.as_mut_ptr();
        *(p as *mut *const u8) = primary_vptr;
        *(p.add(L::Array_ARRAYPARENT_BASE) as *mut *const u8) = parent_vptr;
        *(p.add(L::Array_m_alloc) as *mut *const u8) = alloc;
        // m_data = nullptr, m_size = 0, m_parent = nullptr, m_ndx_in_parent = 0,
        // m_missing_parent_update = false, m_getter = nullptr, m_vtable = nullptr,
        // m_width = 0: all zero, already.
        s
    }
    /// Valid only while `self` is not moved.
    pub fn ptr(&mut self) -> ArrayPtr {
        ArrayPtr(self.buf.as_mut_ptr())
    }
}

/// Placement-construct an `Array`-derived accessor at `p`, as the inline
/// `Array(Allocator&)` constructor does: the two vptrs and `m_alloc`. Fields the
/// C++ constructor leaves indeterminate are zeroed (nothing reads them before
/// `init_from_mem`).
#[inline]
pub unsafe fn construct_array_at(p: *mut u8, primary_vptr: *const u8, parent_vptr: *const u8, alloc: *const u8) {
    ptr::write_bytes(p, 0, L::Array_SIZE);
    *(p as *mut *const u8) = primary_vptr;
    *(p.add(L::Array_ARRAYPARENT_BASE) as *mut *const u8) = parent_vptr;
    *(p.add(L::Array_m_alloc) as *mut *const u8) = alloc;
}
