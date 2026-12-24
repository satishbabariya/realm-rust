//! Port of `upstream/src/realm/array_blobs_big.cpp`.
//!
//! `ArrayBigBlobs : public Array` is a `type_HasRefs` array of refs. Each
//! non-null element points to its own `ArrayBlob` (or, past the 16 MB blob
//! limit, to an Array of blob refs with the context flag set). A null element is
//! ref 0. Strings stored here (`ArrayString` big_strings) carry a zero
//! terminator, which `add_zero_term` adds.
//!
//! No vtable or typeinfo of its own. The object's sole definitions are the
//! eight out-of-line members below.

use crate::abi::array::{destroy_deep_ref, translate, ArrayPtr, MemRef, StackArray, HEADER_SIZE};
use crate::abi::layout as L;
use crate::array_blob::{blob_add, blob_create, blob_replace, get_at as blob_get_at, replace as blob_replace_ab, stack_array_blob, BinaryData};

const NPOS: usize = usize::MAX;

/// `NodeHeader::get_context_flag_from_header`
#[inline]
unsafe fn context_flag_from_header(header: *const u8) -> bool {
    (*header.add(4) & 0x20) != 0
}

/// `NodeHeader::get_size_from_header`
#[inline]
unsafe fn size_from_header(header: *const u8) -> usize {
    crate::abi::array::get_size_from_header(header)
}

extern "C" {
    #[link_name = "_ZTVN5realm5ArrayE"]
    static ARRAY_VTABLE: [*const u8; 0];
}

#[inline]
unsafe fn stack_array(alloc: *const u8) -> StackArray {
    let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
    StackArray::new(vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc)
}

/// `BinaryData ArrayBigBlobs::get_at(size_t ndx, size_t& pos) const noexcept`
#[export_name = "_ZNK5realm13ArrayBigBlobs6get_atEmRm"]
pub unsafe extern "C" fn get_at(this: *const u8, ndx: usize, pos: *mut usize) -> BinaryData {
    let a = ArrayPtr(this.cast_mut());
    let r = a.get_as_ref(ndx);
    if r == 0 {
        return BinaryData { data: core::ptr::null(), size: 0 }; // realm::null()
    }
    let mut blob = stack_array_blob(a.alloc_ptr());
    let b = blob.ptr();
    b.init_from_ref(r);
    blob_get_at(b.0, pos)
}

/// `void ArrayBigBlobs::add(BinaryData value, bool add_zero_term)`
#[export_name = "_ZN5realm13ArrayBigBlobs3addENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, data: *const u8, size: usize, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let a = ArrayPtr(this);
    if data.is_null() {
        a.add(0); // Throws
    } else {
        let mut new_blob = stack_array_blob(a.alloc_ptr());
        let nb = new_blob.ptr();
        blob_create(nb); // Throws
        let r = blob_add(nb, data, size, add_zero_term); // Throws
        a.add(r as i64); // Throws
    }
}

/// `void ArrayBigBlobs::set(size_t ndx, BinaryData value, bool add_zero_term)`
#[export_name = "_ZN5realm13ArrayBigBlobs3setEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, data: *const u8, size: usize, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let a = ArrayPtr(this);
    let r = a.get_as_ref(ndx);

    if r == 0 && data.is_null() {
        return;
    } else if r == 0 && !data.is_null() {
        let mut new_blob = stack_array_blob(a.alloc_ptr());
        let nb = new_blob.ptr();
        blob_create(nb); // Throws
        let new_ref = blob_add(nb, data, size, add_zero_term); // Throws
        a.set_as_ref(ndx, new_ref);
        return;
    } else if r != 0 && !data.is_null() {
        let header = translate(a.alloc_ptr(), r);
        if context_flag_from_header(header) {
            let mut arr = stack_array(a.alloc_ptr());
            let ar = arr.ptr();
            ar.init_from_mem(MemRef { addr: header, r#ref: r });
            ar.set_parent(a.as_array_parent(), ndx);
            let bs = ar.blob_size();
            let new_ref = blob_replace(ar.0, 0, bs, data, size, (add_zero_term) as u32); // Throws
            if new_ref != r {
                a.set_as_ref(ndx, new_ref);
            }
        } else {
            let mut blob = stack_array_blob(a.alloc_ptr());
            let b = blob.ptr();
            b.init_from_mem(MemRef { addr: header, r#ref: r });
            b.set_parent(a.as_array_parent(), ndx);
            let bs = b.blob_size();
            let new_ref = blob_replace_ab(b.0, 0, bs, data, size, (add_zero_term) as u32); // Throws
            if new_ref != r {
                a.set_as_ref(ndx, new_ref);
            }
        }
        return;
    } else if r != 0 && data.is_null() {
        destroy_deep_ref(r, a.alloc_ptr());
        a.set(ndx, 0);
        return;
    }
    // REALM_ASSERT(false): unreachable, and a no-op in release builds.
}

/// `void ArrayBigBlobs::insert(size_t ndx, BinaryData value, bool add_zero_term)`
#[export_name = "_ZN5realm13ArrayBigBlobs6insertEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, data: *const u8, size: usize, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let a = ArrayPtr(this);
    if data.is_null() {
        a.insert(ndx, 0); // Throws
    } else {
        let mut new_blob = stack_array_blob(a.alloc_ptr());
        let nb = new_blob.ptr();
        blob_create(nb); // Throws
        let r = blob_add(nb, data, size, add_zero_term); // Throws
        a.insert(ndx, r as i64); // Throws
    }
}

/// `size_t ArrayBigBlobs::count(BinaryData, bool, size_t, size_t) const noexcept`
#[export_name = "_ZNK5realm13ArrayBigBlobs5countENS_10BinaryDataEbmm"]
pub unsafe extern "C" fn count(this: *const u8, data: *const u8, size: usize, is_string: u32, begin: usize, end: usize) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_string: bool = is_string as u8 != 0;
    let mut num_matches = 0;
    let mut begin_2 = begin;
    loop {
        let ndx = find_first(this, data, size, (is_string) as u32, begin_2, end);
        if ndx == NPOS {
            break;
        }
        num_matches += 1;
        begin_2 = ndx + 1;
    }
    num_matches
}

/// `size_t ArrayBigBlobs::find_first(BinaryData, bool, size_t, size_t) const noexcept`
#[export_name = "_ZNK5realm13ArrayBigBlobs10find_firstENS_10BinaryDataEbmm"]
pub unsafe extern "C" fn find_first(this: *const u8, data: *const u8, value_size: usize, is_string: u32, begin: usize, mut end: usize) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_string: bool = is_string as u8 != 0;
    let a = ArrayPtr(this.cast_mut());
    if end == NPOS {
        end = a.size();
    }

    // Strings stored as blobs are zero-terminated; the value may not be.
    let full_size = if is_string { value_size + 1 } else { value_size };

    if data.is_null() {
        let mut i = begin;
        while i != end {
            if a.get_as_ref(i) == 0 {
                return i;
            }
            i += 1;
        }
    } else {
        let mut i = begin;
        while i != end {
            let r = a.get_as_ref(i);
            if r != 0 {
                let blob_header = translate(a.alloc_ptr(), r);
                let sz = size_from_header(blob_header);
                if sz == full_size {
                    // ArrayBlob::get(header, 0)
                    let blob_value = blob_header.add(HEADER_SIZE);
                    if core::slice::from_raw_parts(blob_value, value_size)
                        == core::slice::from_raw_parts(data, value_size)
                    {
                        return i;
                    }
                }
            }
            i += 1;
        }
    }
    NPOS
}

/// The lambda in inline `BPlusTree<int64_t>::insert(size_t, int64_t)`, called
/// through `FunctionRef` with `obj` = &captured value:
/// `leaf->LeafArray::insert(ndx, value); return leaf->size();`
unsafe extern "C-unwind" fn insert_int_cb(obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    let leaf = ArrayPtr(node.sub(L::BPlusTreeInt_LeafNode_NODE_BASE).add(L::BPlusTreeInt_LeafNode_ARRAY_BASE));
    leaf.insert(ndx, *(obj as *const i64));
    leaf.size()
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    /// `void BPlusTreeBase::bptree_insert(size_t, FunctionRef<size_t(BPlusTreeNode*, size_t)>)`.
    /// FunctionRef is `{void* obj; callback}`, passed in two registers (read
    /// off the oracle's call site).
    #[link_name = "_ZN5realm13BPlusTreeBase13bptree_insertEmNS_4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEE"]
    fn bptree_insert(
        this: *mut u8,
        n: usize,
        obj: *mut u8,
        cb: unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> usize,
    );
}

/// `IntegerColumn::add(int64_t)` → inline `BPlusTree<int64_t>::insert(npos, v)`:
/// `bptree_insert(npos, FunctionRef)` then `m_size++`.
pub(crate) unsafe fn integer_column_add(result: *mut u8, v: i64) {
    integer_column_insert(result, NPOS, v);
}

/// Inline `BPlusTree<int64_t>::insert(n, v)`: `bptree_insert(n, FunctionRef)`
/// then `m_size++`.
pub(crate) unsafe fn integer_column_insert(result: *mut u8, n: usize, v: i64) {
    let mut value = v;
    bptree_insert(result, n, (&mut value as *mut i64).cast(), insert_int_cb);
    *(result.add(L::BPlusTreeBase_m_size) as *mut usize) += 1;
}

/// `void ArrayBigBlobs::find_all(IntegerColumn& result, BinaryData, bool,
/// size_t add_offset, size_t begin, size_t end)`
#[export_name = "_ZN5realm13ArrayBigBlobs8find_allERNS_13IntegerColumnENS_10BinaryDataEbmmm"]
pub unsafe extern "C-unwind" fn find_all(
    this: *mut u8,
    result: *mut u8,
    data: *const u8,
    size: usize,
    is_string: u32,
    add_offset: usize,
    begin: usize,
    end: usize,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_string: bool = is_string as u8 != 0;
    let mut begin_2 = begin;
    loop {
        let ndx = find_first(this, data, size, (is_string) as u32, begin_2, end);
        if ndx == NPOS {
            break;
        }
        // result.add(add_offset + ndx) → BPlusTree<int64_t>::insert(npos, v)
        integer_column_add(result, (add_offset + ndx) as i64);
        begin_2 = ndx + 1;
    }
}

/// `void ArrayBigBlobs::verify() const` — empty without REALM_DEBUG.
#[export_name = "_ZNK5realm13ArrayBigBlobs6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}
