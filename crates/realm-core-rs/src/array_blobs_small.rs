//! Port of `upstream/src/realm/array_blobs_small.cpp`.
//!
//! `ArraySmallBlobs` is the leaf for binary values and for medium strings
//! (`ArrayString` switches to it past 64 bytes). It is a `HasRefs` array with
//! three children:
//!
//! | slot | member | contents |
//! |---|---|---|
//! | 0 | `m_offsets` | end offset of each element in the blob (integer array) |
//! | 1 | `m_blob`    | all element bytes back to back (`ArrayBlob`) |
//! | 2 | `m_nulls`   | 1 = null, 0 = not (integer array) |
//!
//! Strings are stored with a zero terminator, which is counted in the offsets.
//! Every offset and every byte is on disk, as is the order the three children
//! are created in (`create_array`), which decides their refs.
//!
//! ## Layout (measured): `ArraySmallBlobs : public Array`, 448 bytes
//! `m_offsets` at 112, `m_blob` at 224, `m_nulls` at 336 — three embedded
//! accessors, each an `Array` (ArrayBlob adds no fields).

use crate::abi::array::{create_static, translate, ArrayPtr, MemRef, StackArray};
use crate::abi::layout as L;
use crate::array_blob::{self, BinaryData};

const _: () = assert!(L::ArraySmallBlobs_SIZE == 448);

#[inline]
unsafe fn offsets(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(L::ArraySmallBlobs_m_offsets))
}
#[inline]
unsafe fn blob(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(L::ArraySmallBlobs_m_blob))
}
#[inline]
unsafe fn nulls(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(L::ArraySmallBlobs_m_nulls))
}

/// `std::pair<int64_t, int64_t>` — trivially copyable, returned in `rax:rdx`.
#[repr(C)]
struct PairI64 {
    first: i64,
    second: i64,
}

/// `realm::StringData` — `{const char* m_data; size_t m_size}`, `rax:rdx`.
#[repr(C)]
pub struct StringData {
    pub data: *const u8,
    pub size: usize,
}
const _: () = assert!(core::mem::size_of::<StringData>() == L::StringData_SIZE);

extern "C" {
    /// `static int_fast64_t Array::get(const char* header, size_t ndx) noexcept`
    #[link_name = "_ZN5realm5Array3getEPKcm"]
    fn array_get_static(header: *const u8, ndx: usize) -> i64;
    /// `static std::pair<int64_t,int64_t> Array::get_two(const char*, size_t) noexcept`
    #[link_name = "_ZN5realm5Array7get_twoEPKcm"]
    fn array_get_two(header: *const u8, ndx: usize) -> PairI64;
    #[link_name = "_ZTVN5realm5ArrayE"]
    static ARRAY_VTABLE: [*const u8; 0];
}

extern "C-unwind" {
    /// `void Array::set(size_t, int64_t)` — may throw.
    #[link_name = "_ZN5realm5Array3setEml"]
    fn array_set(this: *mut u8, ndx: usize, value: i64);
    /// `void Array::insert(size_t, int_fast64_t)` — may throw.
    #[link_name = "_ZN5realm5Array6insertEml"]
    fn array_insert(this: *mut u8, ndx: usize, value: i64);
    /// `void Array::move(size_t begin, size_t end, size_t dest_begin)` — may throw.
    #[link_name = "_ZN5realm5Array4moveEmmm"]
    fn array_move(this: *mut u8, begin: usize, end: usize, dest_begin: usize);
}

// --- inline Array members this TU used -------------------------------------

/// `Array::adjust(size_t ndx, int_fast64_t diff)`. `v + diff` is signed
/// arithmetic in C++; wrapping is the observed (two's complement) behaviour and
/// the crate traps on overflow, so it is spelled out.
unsafe fn adjust_one(a: ArrayPtr, ndx: usize, diff: i64) {
    if diff != 0 {
        let v = a.get(ndx);
        array_set(a.0, ndx, v.wrapping_add(diff));
    }
}

/// `Array::adjust(size_t begin, size_t end, int_fast64_t diff)`
unsafe fn adjust(a: ArrayPtr, begin: usize, end: usize, diff: i64) {
    if diff != 0 {
        let mut i = begin;
        while i != end {
            adjust_one(a, i, diff);
            i += 1;
        }
    }
}

/// `Array::back()` → `get(m_size - 1)`
unsafe fn back(a: ArrayPtr) -> i64 {
    a.get(a.size() - 1)
}

/// `Array::erase(size_t ndx)`: `move(ndx + 1, size(), ndx)`, then shrink.
unsafe fn array_erase(a: ArrayPtr, ndx: usize) {
    array_move(a.0, ndx + 1, a.size(), ndx);
    a.set_size_field(a.size() - 1);
    a.set_header_size(a.size());
}

/// `Array::insert(size_t, int64_t)`
unsafe fn insert_int(a: ArrayPtr, ndx: usize, v: i64) {
    array_insert(a.0, ndx, v);
}

// --- exported -------------------------------------------------------------

/// `void ArraySmallBlobs::init_from_mem(MemRef) noexcept`
#[export_name = "_ZN5realm15ArraySmallBlobs13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    let a = ArrayPtr(this);
    a.init_from_mem(mem);
    let offsets_ref = a.get_as_ref(0);
    let blob_ref = a.get_as_ref(1);
    let nulls_ref = a.get_as_ref(2);

    offsets(this).init_from_ref(offsets_ref);
    blob(this).init_from_ref(blob_ref);
    nulls(this).init_from_ref(nulls_ref);
}

/// `void ArraySmallBlobs::add(BinaryData value, bool add_zero_term)`
#[export_name = "_ZN5realm15ArraySmallBlobs3addENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let b = blob(this);
    let sz = b.size();
    array_blob::replace(b.0, sz, sz, value.data, value.size, (add_zero_term) as u32);
    let mut end = value.size;
    if add_zero_term {
        end += 1;
    }
    let o = offsets(this);
    if o.size() != 0 {
        end += back(o) as usize;
    }
    o.add(end as i64);
    nulls(this).add(value.data.is_null() as i64);
}

/// `void ArraySmallBlobs::set(size_t ndx, BinaryData value, bool add_zero_term)`
#[export_name = "_ZN5realm15ArraySmallBlobs3setEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let o = offsets(this);
    let start: i64 = if ndx != 0 { o.get(ndx - 1) } else { 0 };
    let current_end: i64 = o.get(ndx);
    let mut stored_size = value.size;
    if add_zero_term {
        stored_size += 1;
    }
    // `(start + stored_size) - current_end`: int64 + size_t is evaluated as
    // unsigned, then stored into int_fast64_t. Same bits as wrapping i64.
    let diff = (start as u64).wrapping_add(stored_size as u64).wrapping_sub(current_end as u64) as i64;
    array_blob::replace(blob(this).0, start as usize, current_end as usize, value.data, value.size, (add_zero_term) as u32);
    adjust(o, ndx, o.size(), diff);
    array_set(nulls(this).0, ndx, value.data.is_null() as i64);
}

/// `void ArraySmallBlobs::insert(size_t ndx, BinaryData value, bool add_zero_term)`
#[export_name = "_ZN5realm15ArraySmallBlobs6insertEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let o = offsets(this);
    let pos: usize = if ndx != 0 { o.get(ndx - 1) as usize } else { 0 };
    // ArrayBlob::insert(pos, ...) → replace(pos, pos, ...)
    array_blob::replace(blob(this).0, pos, pos, value.data, value.size, (add_zero_term) as u32);

    let mut stored_size = value.size;
    if add_zero_term {
        stored_size += 1;
    }
    insert_int(o, ndx, (pos + stored_size) as i64);
    adjust(o, ndx + 1, o.size(), stored_size as i64);
    insert_int(nulls(this), ndx, value.data.is_null() as i64);
}

/// `void ArraySmallBlobs::erase(size_t ndx)`
#[export_name = "_ZN5realm15ArraySmallBlobs5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let o = offsets(this);
    let start: usize = if ndx != 0 { o.get(ndx - 1) as usize } else { 0 };
    let end: usize = o.get(ndx) as usize;

    // ArrayBlob::erase(start, end) → replace(start, end, nullptr, 0)
    array_blob::replace(blob(this).0, start, end, core::ptr::null(), 0, (false) as u32);
    array_erase(o, ndx);
    // `int64_t(start) - end` is size_t arithmetic, then converted to int64.
    adjust(o, ndx, o.size(), (start as u64).wrapping_sub(end as u64) as i64);
    array_erase(nulls(this), ndx);
}

/// `static BinaryData ArraySmallBlobs::get(const char* header, size_t ndx,
/// Allocator&) noexcept`
#[export_name = "_ZN5realm15ArraySmallBlobs3getEPKcmRNS_9AllocatorE"]
pub unsafe extern "C" fn get_static(header: *const u8, ndx: usize, alloc: *const u8) -> BinaryData {
    let ref_val = array_get_static(header, 2);
    let nulls_header = translate(alloc, ref_val as usize);
    let n = array_get_static(nulls_header, ndx);
    let null = n != 0;
    if null {
        return BinaryData { data: core::ptr::null(), size: 0 };
    }

    let p = array_get_two(header, 0);
    let offsets_header = translate(alloc, p.first as usize);
    let blob_header = translate(alloc, p.second as usize);
    let (begin, end);
    if ndx != 0 {
        let p = array_get_two(offsets_header, ndx - 1);
        begin = p.first as usize;
        end = p.second as usize;
    } else {
        begin = 0;
        end = array_get_static(offsets_header, ndx) as usize;
    }
    // ArrayBlob::get(header, pos) = get_data_from_header(header) + pos
    BinaryData { data: blob_header.add(crate::abi::array::HEADER_SIZE).add(begin), size: end - begin }
}

/// `static MemRef ArraySmallBlobs::create_array(size_t size, Allocator&,
/// BinaryData values)`. The three children are created, and so allocated, in
/// slot order; the destroy guards only act on a throw, which aborts here.
#[export_name = "_ZN5realm15ArraySmallBlobs12create_arrayEmRNS_9AllocatorENS_10BinaryDataE"]
pub unsafe extern "C-unwind" fn create_array(size: usize, alloc: *const u8, values: BinaryData) -> MemRef {
    let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
    let mut t = StackArray::new(vt.add(0x10), vt.add(0x50), alloc);
    let top = t.ptr();
    top.create(L::NodeHeader_type_HasRefs, false); // Throws

    {
        // Array::create_array(type_Normal, false, size, 0, alloc) → wtype_Bits
        let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, size, 0, alloc);
        top.add(mem.r#ref as i64); // Throws
    }
    {
        // ArrayBlob::create_array(0, alloc) → wtype_Ignore
        let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Ignore, 0, 0, alloc);
        top.add(mem.r#ref as i64); // Throws
    }
    {
        // Always create a m_nulls array, regardless if its column is marked as nullable or not.
        let value: i64 = if values.data.is_null() { 1 } else { 0 };
        let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, size, value, alloc);
        top.add(mem.r#ref as i64); // Throws
    }

    // Node::get_mem()
    MemRef { addr: top.header(), r#ref: top.r#ref() }
}

/// `size_t ArraySmallBlobs::find_first(BinaryData value, bool is_string,
/// size_t begin, size_t end) const noexcept`
#[export_name = "_ZNK5realm15ArraySmallBlobs10find_firstENS_10BinaryDataEbmm"]
pub unsafe extern "C" fn find_first(
    this: *mut u8,
    value: BinaryData,
    is_string: u32,
    begin: usize,
    mut end: usize,
) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_string: bool = is_string as u8 != 0;
    let o = offsets(this);
    let n = nulls(this);
    let sz = o.size(); // ArraySmallBlobs::size() is m_offsets.size()
    if end == usize::MAX {
        end = sz;
    }

    if value.data.is_null() {
        let mut i = begin;
        while i != end {
            if n.get(i) != 0 {
                return i;
            }
            i += 1;
        }
    } else {
        // When strings are stored as blobs, they are always zero-terminated
        // but the value we get as input might not be.
        let value_size = value.size;
        let full_size = if is_string { value_size + 1 } else { value_size };

        let mut start_ofs: usize = if begin != 0 { o.get(begin - 1) as usize } else { 0 };
        let mut i = begin;
        while i != end {
            let end_ofs = o.get(i) as usize;
            let this_size = end_ofs.wrapping_sub(start_ofs);
            if n.get(i) == 0 && this_size == full_size {
                let blob_value = blob(this).data().add(start_ofs);
                if core::slice::from_raw_parts(blob_value, value_size)
                    == core::slice::from_raw_parts(value.data, value_size)
                {
                    return i;
                }
            }
            start_ofs = end_ofs;
            i += 1;
        }
    }

    usize::MAX // not_found
}

/// `StringData ArraySmallBlobs::get_string_legacy(size_t ndx) const`
#[export_name = "_ZNK5realm15ArraySmallBlobs17get_string_legacyEm"]
pub unsafe extern "C" fn get_string_legacy(this: *mut u8, ndx: usize) -> StringData {
    let a = ArrayPtr(this);
    // In file format versions prior to 10 a true value means that the element is not null
    if a.size() == 3 && nulls(this).get(ndx) == 0 {
        StringData { data: core::ptr::null(), size: 0 }
    } else {
        let o = offsets(this);
        let begin: usize = if ndx != 0 { o.get(ndx - 1) as usize } else { 0 };
        let end: usize = o.get(ndx) as usize;
        StringData { data: blob(this).data().add(begin), size: (end - begin) - 1 }
    }
}
