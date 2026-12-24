//! Port of `upstream/src/realm/array_binary.cpp`.
//!
//! `ArrayBinary : public ArrayPayload` is the leaf accessor for binary columns.
//! It owns one of two leaf formats, placement-constructed in `m_storage`:
//!
//! - `ArraySmallBlobs` (offsets + blob + nulls, context flag clear) while every
//!   value is at most `small_blob_max_size` = 64 bytes, and
//! - `ArrayBigBlobs` (one ref per value, context flag set) after the first larger
//!   value arrives. The switch (`upgrade_leaf`) copies every value into a new
//!   big-blobs node, destroys the small node and its three children, and
//!   re-points the parent. It never goes back.
//!
//! The context flag in the leaf's header is what `init_from_mem` reads to pick
//! the format, so the threshold and the copy order both decide on-disk bytes.
//!
//! ## Layout (measured): 480 bytes
//! `ArrayPayload` vptr at 0, `m_alloc` at 8, `m_arr` at 16 (always
//! `this + m_storage`), `m_storage` at 24 (448 bytes, room for either leaf),
//! `m_is_big` at 472.
//!
//! This object is also the only definer, besides `array_string.o`, of the
//! (inline, COMDAT) vtables, typeinfo and destructors of `ArraySmallBlobs` and
//! `ArrayBigBlobs`, so they are defined here too.

use crate::abi::array::{construct_array_at, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_blob::{array_blob_vptrs, BinaryData};
use crate::array_blobs_big as big;
use crate::array_blobs_small as small;

const _: () = assert!(L::ArrayBinary_SIZE == 0x1e0);
const _: () = assert!(L::ArrayBinary_m_storage + L::ArraySmallBlobs_SIZE <= L::ArrayBinary_m_is_big);
const _: () = assert!(L::ArrayBigBlobs_SIZE <= L::ArraySmallBlobs_SIZE);

/// `ArrayBinary::small_blob_max_size`
const SMALL_BLOB_MAX_SIZE: usize = 64;

/// `type_Binary` (4) + 1, the `Mixed::m_type` of a non-null binary.
const MIXED_TYPE_BINARY: u32 = 5;

/// Primary-vtable byte offset of `init_from_ref` (after D1, D0).
const INIT_FROM_REF_VOFF: usize = 2 * 8;

// --- fields -----------------------------------------------------------------

#[inline]
unsafe fn alloc_of(this: *const u8) -> *const u8 {
    *(this.add(L::ArrayBinary_m_alloc) as *const *const u8)
}
#[inline]
unsafe fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(*(this.add(L::ArrayBinary_m_arr) as *const *mut u8))
}
#[inline]
unsafe fn storage(this: *mut u8) -> *mut u8 {
    this.add(L::ArrayBinary_m_storage)
}
#[inline]
unsafe fn is_big(this: *const u8) -> bool {
    *this.add(L::ArrayBinary_m_is_big) != 0
}
#[inline]
unsafe fn set_is_big(this: *mut u8, v: bool) {
    *this.add(L::ArrayBinary_m_is_big) = v as u8;
}

/// `NodeHeader::get_context_flag_from_header`
#[inline]
unsafe fn context_flag_from_header(header: *const u8) -> bool {
    (*header.add(4) & 0x20) != 0
}

// --- placement constructors (inline in C++) ----------------------------------

/// `new (p) ArraySmallBlobs(alloc)`: the Array base, the three member accessors,
/// and `m_offsets/m_blob/m_nulls.set_parent(this, 0/1/2)`.
pub(crate) unsafe fn construct_small(p: *mut u8, alloc: *const u8) {
    let vt = (&raw const blob_classes::small_rtti::VTABLE).cast::<u8>();
    construct_array_at(p, vt.add(L::ArraySmallBlobs_VT_NODE), vt.add(L::ArraySmallBlobs_VT_PARENT), alloc);
    let avt = (&raw const ARRAY_VTABLE).cast::<u8>();
    let (bvt_node, bvt_parent) = array_blob_vptrs();
    let o = p.add(L::ArraySmallBlobs_m_offsets);
    let b = p.add(L::ArraySmallBlobs_m_blob);
    let n = p.add(L::ArraySmallBlobs_m_nulls);
    construct_array_at(o, avt.add(L::Array_VT_NODE), avt.add(L::Array_VT_PARENT), alloc);
    construct_array_at(b, bvt_node, bvt_parent, alloc);
    construct_array_at(n, avt.add(L::Array_VT_NODE), avt.add(L::Array_VT_PARENT), alloc);
    let parent = ArrayPtr(p).as_array_parent();
    ArrayPtr(o).set_parent(parent, 0);
    ArrayPtr(b).set_parent(parent, 1);
    ArrayPtr(n).set_parent(parent, 2);
}

/// `new (p) ArrayBigBlobs(alloc, nullable)`
pub(crate) unsafe fn construct_big(p: *mut u8, alloc: *const u8, nullable: bool) {
    let vt = (&raw const blob_classes::big_rtti::VTABLE).cast::<u8>();
    construct_array_at(p, vt.add(L::ArrayBigBlobs_VT_NODE), vt.add(L::ArrayBigBlobs_VT_PARENT), alloc);
    *p.add(L::ArrayBigBlobs_m_nullable) = nullable as u8;
}

extern "C" {
    #[link_name = "_ZTVN5realm5ArrayE"]
    static ARRAY_VTABLE: [*const u8; 0];
}

// --- ArraySmallBlobs inline members ------------------------------------------

pub(crate) mod sb {
    use super::*;

    #[inline]
    pub unsafe fn offsets(p: ArrayPtr) -> ArrayPtr {
        ArrayPtr(p.0.add(L::ArraySmallBlobs_m_offsets))
    }
    #[inline]
    pub unsafe fn blob(p: ArrayPtr) -> ArrayPtr {
        ArrayPtr(p.0.add(L::ArraySmallBlobs_m_blob))
    }
    #[inline]
    pub unsafe fn nulls(p: ArrayPtr) -> ArrayPtr {
        ArrayPtr(p.0.add(L::ArraySmallBlobs_m_nulls))
    }

    /// `ArraySmallBlobs::create()`
    pub unsafe fn create(p: ArrayPtr) {
        let defaults = BinaryData { data: core::ptr::null(), size: 0 };
        let mem = small::create_array(0, p.alloc_ptr(), defaults); // Throws
        small::init_from_mem(p.0, mem);
    }

    /// `ArraySmallBlobs::size()` → `m_offsets.size()`
    #[inline]
    pub unsafe fn size(p: ArrayPtr) -> usize {
        offsets(p).size()
    }

    /// `ArraySmallBlobs::get(size_t)`
    pub unsafe fn get(p: ArrayPtr, ndx: usize) -> BinaryData {
        if nulls(p).get(ndx) != 0 {
            return BinaryData { data: core::ptr::null(), size: 0 };
        }
        let o = offsets(p);
        let begin = if ndx != 0 { o.get(ndx - 1) as usize } else { 0 };
        let end = o.get(ndx) as usize;
        // `ArrayBlob::get(begin)` → `m_data + begin`
        BinaryData { data: blob(p).data().add(begin), size: end - begin }
    }

    /// `ArraySmallBlobs::is_null(size_t)`
    #[inline]
    pub unsafe fn is_null(p: ArrayPtr, ndx: usize) -> bool {
        nulls(p).get(ndx) != 0
    }

    /// `ArraySmallBlobs::truncate(size_t)`
    pub unsafe fn truncate(p: ArrayPtr, new_size: usize) {
        let sz = if new_size != 0 { offsets(p).get(new_size - 1) as usize } else { 0 };
        offsets(p).truncate(new_size);
        blob(p).truncate(sz);
        nulls(p).truncate(new_size);
    }

    /// `ArraySmallBlobs::clear()`: each child `Array::clear()` → `truncate(0)`.
    pub unsafe fn clear(p: ArrayPtr) {
        blob(p).truncate(0);
        offsets(p).truncate(0);
        nulls(p).truncate(0);
    }

    /// `ArraySmallBlobs::destroy()`
    pub unsafe fn destroy(p: ArrayPtr) {
        blob(p).destroy();
        offsets(p).destroy();
        nulls(p).destroy();
        p.destroy();
    }
}

// --- ArrayBigBlobs inline members --------------------------------------------

pub(crate) mod bb {
    use super::*;

    /// `ArrayBigBlobs::create()` → `Array::create(type_HasRefs, context_flag = true)`
    pub unsafe fn create(p: ArrayPtr) {
        p.create(L::NodeHeader_type_HasRefs, true); // Throws
    }

    /// `ArrayBigBlobs::get(size_t)`
    pub unsafe fn get(p: ArrayPtr, ndx: usize) -> BinaryData {
        let r = p.get_as_ref(ndx);
        if r == 0 {
            return BinaryData { data: core::ptr::null(), size: 0 };
        }
        let blob_header = translate(p.alloc_ptr(), r);
        if !context_flag_from_header(blob_header) {
            let value = blob_header.add(crate::abi::array::HEADER_SIZE);
            let sz = crate::abi::array::get_size_from_header(blob_header);
            return BinaryData { data: value, size: sz };
        }
        BinaryData { data: core::ptr::null(), size: 0 }
    }

    /// `ArrayBigBlobs::is_null(size_t)`
    #[inline]
    pub unsafe fn is_null(p: ArrayPtr, ndx: usize) -> bool {
        p.get_as_ref(ndx) == 0
    }

    /// `ArrayBigBlobs::erase(size_t)`
    pub unsafe fn erase(p: ArrayPtr, ndx: usize) {
        let blob_ref = p.get_as_ref(ndx);
        if blob_ref != 0 {
            crate::abi::array::destroy_deep_ref(blob_ref, p.alloc_ptr());
        }
        p.erase(ndx);
    }

    #[inline]
    pub unsafe fn add(p: ArrayPtr, v: BinaryData) {
        big::add(p.0, v.data, v.size, (false) as u32);
    }
}

// --- exported -----------------------------------------------------------------

/// `ArrayBinary::ArrayBinary(Allocator&)`
#[export_name = "_ZN5realm11ArrayBinaryC2ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_c2(this: *mut u8, alloc: *const u8) {
    let vt = (&raw const blob_classes::VTABLE).cast::<u8>();
    *(this as *mut *const u8) = vt.add(L::ArrayBinary_VT_PAYLOAD);
    *(this.add(L::ArrayBinary_m_alloc) as *mut *const u8) = alloc;
    set_is_big(this, false);
    let s = storage(this);
    construct_small(s, alloc);
    *(this.add(L::ArrayBinary_m_arr) as *mut *mut u8) = s;
}
#[export_name = "_ZN5realm11ArrayBinaryC1ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_c1(this: *mut u8, alloc: *const u8) {
    ctor_c2(this, alloc)
}

/// `void ArrayBinary::create()`
#[export_name = "_ZN5realm11ArrayBinary6createEv"]
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    sb::create(arr(this));
}

/// `void ArrayBinary::init_from_mem(MemRef) noexcept`
#[export_name = "_ZN5realm11ArrayBinary13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    let header = mem.addr;
    let a = arr(this);
    let parent = a.parent();
    let ndx_in_parent = a.ndx_in_parent();

    let big_ = context_flag_from_header(header);
    set_is_big(this, big_);
    let s = storage(this);
    if !big_ {
        construct_small(s, alloc_of(this));
        small::init_from_mem(s, mem);
    } else {
        construct_big(s, alloc_of(this), true);
        ArrayPtr(s).init_from_mem(mem);
    }
    arr(this).set_parent(parent, ndx_in_parent);
}

/// `void ArrayBinary::init_from_ref(ref_type) noexcept override` (inline; this
/// object's weak copy is the only one).
#[export_name = "_ZN5realm11ArrayBinary13init_from_refEm"]
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    init_from_mem(this, MemRef { addr: translate(alloc_of(this), r#ref), r#ref });
}

/// `void ArrayBinary::init_from_parent()` — `init_from_ref` is a virtual call.
#[export_name = "_ZN5realm11ArrayBinary16init_from_parentEv"]
pub unsafe extern "C" fn init_from_parent(this: *mut u8) {
    let r = arr(this).get_ref_from_parent();
    let vptr = *(this as *const *const u8);
    let f: unsafe extern "C" fn(*mut u8, usize) =
        core::mem::transmute(*(vptr.add(INIT_FROM_REF_VOFF) as *const *const u8));
    f(this, r);
}

/// `size_t ArrayBinary::size() const`
#[export_name = "_ZNK5realm11ArrayBinary4sizeEv"]
pub unsafe extern "C" fn size(this: *const u8) -> usize {
    if !is_big(this) {
        sb::size(arr(this))
    } else {
        arr(this).size()
    }
}

/// `bool ArrayBinary::upgrade_leaf(size_t value_size)`
#[export_name = "_ZN5realm11ArrayBinary12upgrade_leafEm"]
pub unsafe extern "C-unwind" fn upgrade_leaf(this: *mut u8, value_size: usize) -> bool {
    if is_big(this) {
        return true;
    }
    if value_size <= SMALL_BLOB_MAX_SIZE {
        return false;
    }

    // Upgrade root leaf from small to big blobs
    let small_blobs = arr(this);
    let alloc = alloc_of(this);
    #[repr(C, align(8))]
    struct Buf([u8; L::ArrayBigBlobs_SIZE]);
    let mut buf = Buf([0; L::ArrayBigBlobs_SIZE]);
    let big_blobs = ArrayPtr(buf.0.as_mut_ptr());
    construct_big(big_blobs.0, alloc, true);
    bb::create(big_blobs); // Throws

    let n = sb::size(small_blobs);
    for i in 0..n {
        bb::add(big_blobs, sb::get(small_blobs, i)); // Throws
    }
    let parent = small_blobs.parent();
    let ndx_in_parent = small_blobs.ndx_in_parent();
    sb::destroy(small_blobs);

    let s = storage(this);
    construct_big(s, alloc, true);
    let a = ArrayPtr(s);
    a.init_from_mem(big_blobs.get_mem());
    a.set_parent(parent, ndx_in_parent);
    a.update_parent(); // Throws

    set_is_big(this, true);
    true
}

/// `void ArrayBinary::add(BinaryData)`
#[export_name = "_ZN5realm11ArrayBinary3addENS_10BinaryDataE"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: BinaryData) {
    if !upgrade_leaf(this, value.size) {
        small::add(arr(this).0, value, (false) as u32);
    } else {
        big::add(arr(this).0, value.data, value.size, (false) as u32);
    }
}

/// `void ArrayBinary::set(size_t, BinaryData)`
#[export_name = "_ZN5realm11ArrayBinary3setEmNS_10BinaryDataE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: BinaryData) {
    if !upgrade_leaf(this, value.size) {
        small::set(arr(this).0, ndx, value, (false) as u32);
    } else {
        big::set(arr(this).0, ndx, value.data, value.size, (false) as u32);
    }
}

/// `void ArrayBinary::insert(size_t, BinaryData)`
#[export_name = "_ZN5realm11ArrayBinary6insertEmNS_10BinaryDataE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: BinaryData) {
    if !upgrade_leaf(this, value.size) {
        small::insert(arr(this).0, ndx, value, (false) as u32);
    } else {
        big::insert(arr(this).0, ndx, value.data, value.size, (false) as u32);
    }
}

/// `BinaryData ArrayBinary::get(size_t) const`
#[export_name = "_ZNK5realm11ArrayBinary3getEm"]
pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> BinaryData {
    if !is_big(this) {
        sb::get(arr(this), ndx)
    } else {
        bb::get(arr(this), ndx)
    }
}

/// `BinaryData ArrayBinary::get_at(size_t, size_t& pos) const`
#[export_name = "_ZNK5realm11ArrayBinary6get_atEmRm"]
pub unsafe extern "C" fn get_at(this: *const u8, ndx: usize, pos: *mut usize) -> BinaryData {
    if !is_big(this) {
        *pos = 0;
        sb::get(arr(this), ndx)
    } else {
        big::get_at(arr(this).0, ndx, pos)
    }
}

/// `Mixed ArrayBinary::get_any(size_t) const override` → `Mixed(get(ndx))`.
/// `Mixed` is returned through `sret`. A null value sets only `m_type = 0`.
#[export_name = "_ZNK5realm11ArrayBinary7get_anyEm"]
pub unsafe extern "C" fn get_any(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
    let v = get(this, ndx);
    if !v.data.is_null() {
        ret.add(L::Mixed_m_type).cast::<u32>().write(MIXED_TYPE_BINARY);
        ret.add(L::Mixed_binary_val).cast::<BinaryData>().write(v);
    } else {
        ret.add(L::Mixed_m_type).cast::<u32>().write(0);
    }
    ret
}

/// `bool ArrayBinary::is_null(size_t) const`
#[export_name = "_ZNK5realm11ArrayBinary7is_nullEm"]
pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
    if !is_big(this) {
        sb::is_null(arr(this), ndx)
    } else {
        bb::is_null(arr(this), ndx)
    }
}

/// `void ArrayBinary::erase(size_t)`
#[export_name = "_ZN5realm11ArrayBinary5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    if !is_big(this) {
        small::erase(arr(this).0, ndx);
    } else {
        bb::erase(arr(this), ndx);
    }
}

/// `void ArrayBinary::move(ArrayBinary& dst, size_t ndx)`
#[export_name = "_ZN5realm11ArrayBinary4moveERS0_m"]
pub unsafe extern "C-unwind" fn r#move(this: *mut u8, dst: *mut u8, ndx: usize) {
    let sz = size(this);
    for i in ndx..sz {
        add(dst, get(this, i));
    }
    if !is_big(this) {
        sb::truncate(arr(this), ndx);
    } else {
        arr(this).truncate_and_destroy_children(ndx);
    }
}

/// `void ArrayBinary::clear()`
#[export_name = "_ZN5realm11ArrayBinary5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    if !is_big(this) {
        sb::clear(arr(this));
    } else {
        arr(this).truncate_and_destroy_children(0);
    }
}

/// `size_t ArrayBinary::find_first(BinaryData, size_t begin, size_t end) const noexcept`
#[export_name = "_ZNK5realm11ArrayBinary10find_firstENS_10BinaryDataEmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: BinaryData, begin: usize, end: usize) -> usize {
    if !is_big(this) {
        small::find_first(arr(this).0, value, (false) as u32, begin, end)
    } else {
        big::find_first(arr(this).0, value.data, value.size, (false) as u32, begin, end)
    }
}

/// `void ArrayBinary::verify() const` — empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm11ArrayBinary6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

// --- RTTI, vtables, destructors -------------------------------------------------

pub mod blob_classes {
    use crate::abi::layout as L;

    #[repr(transparent)]
    pub struct Slot(pub *const u8);
    unsafe impl Sync for Slot {}

    extern "C" {
        #[link_name = "_ZdlPvm"]
        pub fn operator_delete_sized(p: *mut u8, size: usize);
        #[link_name = "_ZN5realm12ArrayPayloadD2Ev"]
        fn array_payload_d2(this: *mut u8);
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        pub static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTIN5realm5ArrayE"]
        pub static TYPEINFO_ARRAY: u8;
        #[link_name = "_ZTIN5realm12ArrayPayloadE"]
        static TYPEINFO_ARRAY_PAYLOAD: u8;
        #[link_name = "_ZNK5realm4Node13calc_byte_lenEmm"]
        pub fn node_calc_byte_len_();
        #[link_name = "_ZNK5realm4Node15calc_item_countEmm"]
        pub fn node_calc_item_count_();
        #[link_name = "_ZN5realm5Array16update_child_refEmm"]
        pub fn array_update_child_ref_();
        #[link_name = "_ZNK5realm5Array13get_child_refEm"]
        pub fn array_get_child_ref_();
        #[link_name = "_ZThn56_NK5realm5Array13get_child_refEm"]
        pub fn thunk56_get_child_ref_();
        #[link_name = "_ZThn56_N5realm5Array16update_child_refEmm"]
        pub fn thunk56_update_child_ref_();
        #[link_name = "_ZN5realm11ArrayBinary10set_parentEPNS_11ArrayParentEm"]
        fn set_parent_();
        #[link_name = "_ZNK5realm12ArrayPayload9need_specEv"]
        fn need_spec_();
        #[link_name = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm"]
        fn set_spec_();
    }

    pub const fn fp(f: unsafe extern "C" fn()) -> Slot {
        Slot(f as *const u8)
    }
    pub const fn word(v: i64) -> Slot {
        Slot(v as usize as *const u8)
    }

    /// `vtable`/typeinfo/destructors of an `Array` subclass that adds no
    /// virtuals and has a trivial destructor (`ArraySmallBlobs`,
    /// `ArrayBigBlobs`): 14 slots, as `objdump -r` of the oracle object shows.
    macro_rules! array_subclass_rtti {
        (mod $m:ident; name = $name:literal; size = $size:expr;) => {
            pub mod $m {
                use super::*;

                #[export_name = concat!("_ZN5realm", $name, "D2Ev")]
                pub extern "C" fn dtor_d2(_this: *mut u8) {}
                #[export_name = concat!("_ZN5realm", $name, "D1Ev")]
                pub extern "C" fn dtor_d1(_this: *mut u8) {}
                #[export_name = concat!("_ZN5realm", $name, "D0Ev")]
                pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
                    operator_delete_sized(this, $size);
                }
                #[export_name = concat!("_ZThn56_N5realm", $name, "D1Ev")]
                pub extern "C" fn thunk56_d1(_this: *mut u8) {}
                #[export_name = concat!("_ZThn56_N5realm", $name, "D0Ev")]
                pub unsafe extern "C" fn thunk56_d0(this: *mut u8) {
                    dtor_d0(this.sub(L::Array_ARRAYPARENT_BASE));
                }

                const NAME: &str = concat!("N5realm", $name, "E\0");
                #[export_name = concat!("_ZTSN5realm", $name, "E")]
                pub static TYPEINFO_NAME: [u8; NAME.len()] = {
                    let b = NAME.as_bytes();
                    let mut a = [0u8; NAME.len()];
                    let mut i = 0;
                    while i < b.len() {
                        a[i] = b[i];
                        i += 1;
                    }
                    a
                };

                #[export_name = concat!("_ZTIN5realm", $name, "E")]
                pub static TYPEINFO: [Slot; 3] = [
                    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
                    Slot(TYPEINFO_NAME.as_ptr()),
                    Slot(&raw const TYPEINFO_ARRAY),
                ];

                #[export_name = concat!("_ZTVN5realm", $name, "E")]
                pub static VTABLE: [Slot; 14] = [
                    word(0),
                    Slot(TYPEINFO.as_ptr().cast()),
                    Slot(dtor_d1 as *const u8),
                    Slot(dtor_d0 as *const u8),
                    fp(node_calc_byte_len_),
                    fp(node_calc_item_count_),
                    fp(array_update_child_ref_),
                    fp(array_get_child_ref_),
                    word(-(L::Array_ARRAYPARENT_BASE as i64)),
                    Slot(TYPEINFO.as_ptr().cast()),
                    Slot(thunk56_d1 as *const u8),
                    Slot(thunk56_d0 as *const u8),
                    fp(thunk56_get_child_ref_),
                    fp(thunk56_update_child_ref_),
                ];
            }
        };
    }

    array_subclass_rtti! { mod small_rtti; name = "15ArraySmallBlobs"; size = L::ArraySmallBlobs_SIZE; }
    array_subclass_rtti! { mod big_rtti; name = "13ArrayBigBlobs"; size = L::ArrayBigBlobs_SIZE; }

    const _: () = assert!(L::ArraySmallBlobs_VT_NODE == 0x10 && L::ArraySmallBlobs_VT_PARENT == 0x50);
    const _: () = assert!(L::ArrayBigBlobs_VT_NODE == 0x10 && L::ArrayBigBlobs_VT_PARENT == 0x50);
    const _: () = assert!(L::ArrayBigBlobs_SIZE == 0x70 && L::ArraySmallBlobs_SIZE == 0x1c0);

    // ArrayBinary: destructors store ArrayBinary's own primary vptr, then
    // tail-call ~ArrayPayload (what GCC emitted).

    #[export_name = "_ZN5realm11ArrayBinaryD2Ev"]
    pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
        *(this as *mut *const u8) = VTABLE.as_ptr().cast::<u8>().wrapping_add(L::ArrayBinary_VT_PAYLOAD);
        array_payload_d2(this);
    }
    #[export_name = "_ZN5realm11ArrayBinaryD1Ev"]
    pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
        dtor_d2(this);
    }
    #[export_name = "_ZN5realm11ArrayBinaryD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        dtor_d2(this);
        operator_delete_sized(this, L::ArrayBinary_SIZE);
    }

    #[export_name = "_ZTSN5realm11ArrayBinaryE"]
    pub static TYPEINFO_NAME: [u8; 22] = *b"N5realm11ArrayBinaryE\0";

    #[export_name = "_ZTIN5realm11ArrayBinaryE"]
    pub static TYPEINFO: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TYPEINFO_NAME.as_ptr()),
        Slot(&raw const TYPEINFO_ARRAY_PAYLOAD),
    ];

    #[export_name = "_ZTVN5realm11ArrayBinaryE"]
    pub static VTABLE: [Slot; 9] = [
        word(0),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(dtor_d1 as *const u8),
        Slot(dtor_d0 as *const u8),
        Slot(super::init_from_ref as *const u8),
        fp(set_parent_),
        Slot(super::get_any as *const u8),
        fp(need_spec_),
        fp(set_spec_),
    ];
    const _: () = assert!(L::ArrayBinary_VT_PAYLOAD == 0x10);
}
