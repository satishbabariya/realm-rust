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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::slice;

use crate::abi::array::{
    construct_array_at, destroy_deep_ref, header_at, stack_array, translate, ArrayPtr, MemRef, HEADER_SIZE,
};
use crate::abi::layout as L;
use crate::array_binary::blob_classes::big_rtti;
use crate::array_blob::{self, blob_add, blob_create, blob_replace, stack_array_blob, BinaryData};
use crate::bplustree::base_bptree_insert;
use crate::types::FunctionRef;

const NPOS: usize = usize::MAX;

/// A C++ `ArrayBigBlobs`. It is **attached** when its array is; every element is
/// then 0 (null) or the ref of a blob.
#[derive(Clone, Copy)]
pub(crate) struct BigBlobs(pub(crate) ArrayPtr);

impl BigBlobs {
    pub(crate) fn new(this: *mut u8) -> Self {
        BigBlobs(ArrayPtr(this))
    }

    /// `new (p) ArrayBigBlobs(alloc, nullable)`
    ///
    /// # Safety
    /// `p` must be writable for `ArrayBigBlobs_SIZE` bytes and aligned to 8.
    /// `alloc` must be a valid allocator for as long as the leaf is used.
    pub(crate) unsafe fn construct_at(p: *mut u8, alloc: *const u8, nullable: bool) -> Self {
        let vt = (&raw const big_rtti::VTABLE).cast::<u8>();
        let (node, parent) = (vt.wrapping_add(L::ArrayBigBlobs_VT_NODE), vt.wrapping_add(L::ArrayBigBlobs_VT_PARENT));
        // SAFETY: the array and the flag are inside the object, and the vptrs are
        // the class's own.
        unsafe {
            construct_array_at(p, node, parent, alloc);
            *p.add(L::ArrayBigBlobs_m_nullable) = u8::from(nullable);
        }
        BigBlobs::new(p)
    }

    /// `ArrayBigBlobs::create()` → `Array::create(type_HasRefs, context_flag = true)`
    ///
    /// # Safety
    /// Needs a constructed leaf.
    pub(crate) unsafe fn create(self) {
        // SAFETY: same contract.
        unsafe { self.0.create(L::NodeHeader_type_HasRefs, true) } // Throws
    }

    /// `ArrayBigBlobs::is_null(size_t)`
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    pub(crate) unsafe fn is_null(self, ndx: usize) -> bool {
        // SAFETY: same contract.
        unsafe { self.0.get_as_ref(ndx) == 0 }
    }

    /// `ArrayBigBlobs::get(size_t)`: null for a null element, and also for one
    /// that is split over several nodes, which only `get_at` can read. The result
    /// points into the blob, so it is valid until the element changes.
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    pub(crate) unsafe fn get(self, ndx: usize) -> BinaryData {
        // SAFETY: a nonzero element is a valid ref, so it translates to a node:
        // a header, then the payload.
        unsafe {
            let r = self.0.get_as_ref(ndx);
            if r == 0 {
                return BinaryData::NULL;
            }
            let addr = translate(self.0.alloc_ptr(), r);
            let header = header_at(addr);
            if header.context_flag() {
                return BinaryData::NULL;
            }
            BinaryData { data: addr.add(HEADER_SIZE), size: header.size() }
        }
    }

    /// `ArrayBigBlobs::erase(size_t)`
    ///
    /// # Safety
    /// Needs an attached leaf with a valid or null parent and more than `ndx`
    /// elements. Nothing may use the element's blob after this call.
    pub(crate) unsafe fn erase(self, ndx: usize) {
        // SAFETY: same contract.
        unsafe {
            let blob_ref = self.0.get_as_ref(ndx);
            if blob_ref != 0 {
                destroy_deep_ref(blob_ref, self.0.alloc_ptr());
            }
            self.0.erase(ndx);
        }
    }

    /// `ArrayBlob new_blob(m_alloc); new_blob.create(); new_blob.add(...)`: the ref
    /// of a new blob that holds `value`.
    ///
    /// # Safety
    /// Needs a constructed leaf. `value` must be readable.
    unsafe fn new_blob(self, value: BinaryData, add_zero_term: bool) -> usize {
        // SAFETY: the blob is constructed and attached before use, and stays in
        // place.
        unsafe {
            let mut blob = stack_array_blob(self.0.alloc_ptr());
            let b = blob.ptr();
            blob_create(b); // Throws
            blob_add(b, value.data, value.size, add_zero_term) // Throws
        }
    }

    /// The first match in `begin..end`; `end` may be `NPOS` for the size. `value`
    /// is as for [`find_first`].
    ///
    /// # Safety
    /// As for [`find_first`].
    unsafe fn find(self, value: BinaryData, is_string: bool, begin: usize, end: usize) -> Option<usize> {
        // SAFETY: every index is below the leaf's size. A nonzero element is a
        // valid ref, and its size is checked before the bytes are compared.
        unsafe {
            let end = if end == NPOS { self.0.size() } else { end };
            if value.is_null() {
                return (begin..end).find(|&i| self.is_null(i));
            }

            let value = slice::from_raw_parts(value.data, value.size);
            // Strings stored as blobs are zero-terminated; the value may not be.
            let full_size = value.len() + usize::from(is_string);
            (begin..end).find(|&i| {
                let r = self.0.get_as_ref(i);
                if r == 0 {
                    return false;
                }
                let addr = translate(self.0.alloc_ptr(), r);
                header_at(addr).size() == full_size
                    && slice::from_raw_parts(addr.add(HEADER_SIZE), value.len()) == value
            })
        }
    }
}

// --- exported -------------------------------------------------------------

/// `BinaryData ArrayBigBlobs::get_at(size_t ndx, size_t& pos) const noexcept`
///
/// # Safety
/// `this` must be an attached `ArrayBigBlobs` with more than `ndx` elements, and
/// `pos` valid for reads and writes.
#[export_name = "_ZNK5realm13ArrayBigBlobs6get_atEmRm"]
pub unsafe extern "C" fn get_at(this: *const u8, ndx: usize, pos: *mut usize) -> BinaryData {
    let a = ArrayPtr(this.cast_mut());
    // SAFETY: a nonzero element is a valid blob ref; the accessor is constructed
    // and attached before use and stays in place.
    unsafe {
        let r = a.get_as_ref(ndx);
        if r == 0 {
            return BinaryData::NULL;
        }
        let mut blob = stack_array_blob(a.alloc_ptr());
        let b = blob.ptr();
        b.init_from_ref(r);
        array_blob::get_at(b.0, pos)
    }
}

/// `void ArrayBigBlobs::add(BinaryData value, bool add_zero_term)`
///
/// # Safety
/// `this` must be an attached `ArrayBigBlobs` with a valid or null parent.
/// `value.data` must be null or readable for `value.size` bytes.
#[export_name = "_ZN5realm13ArrayBigBlobs3addENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let leaf = BigBlobs::new(this);
    // SAFETY: same contract.
    unsafe {
        let r = if value.is_null() { 0 } else { leaf.new_blob(value, add_zero_term) };
        leaf.0.add(r as i64); // Throws
    }
}

/// `void ArrayBigBlobs::set(size_t ndx, BinaryData value, bool add_zero_term)`
///
/// # Safety
/// As for [`add`], and the leaf must have more than `ndx` elements. `value` must
/// not point into the element it replaces.
#[export_name = "_ZN5realm13ArrayBigBlobs3setEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let leaf = BigBlobs::new(this);
    let a = leaf.0;
    // SAFETY: the leaf is attached, and a nonzero element is the ref of a blob.
    // `node` is constructed and attached before use and stays in place.
    unsafe {
        let r = a.get_as_ref(ndx);
        match (r != 0, !value.is_null()) {
            (false, false) => {}
            (false, true) => a.set_as_ref(ndx, leaf.new_blob(value, add_zero_term)),
            (true, true) => {
                let addr = translate(a.alloc_ptr(), r);
                let split = header_at(addr).context_flag();
                let mut node = if split { stack_array(a.alloc_ptr()) } else { stack_array_blob(a.alloc_ptr()) };
                let node = node.ptr();
                node.init_from_mem(MemRef { addr, r#ref: r });
                node.set_parent(a.as_array_parent(), ndx);
                let replace = if split { blob_replace } else { array_blob::replace };
                let size = node.blob_size();
                let new_ref = replace(node.0, 0, size, value.data, value.size, u32::from(add_zero_term)); // Throws
                if new_ref != r {
                    a.set_as_ref(ndx, new_ref);
                }
            }
            (true, false) => {
                destroy_deep_ref(r, a.alloc_ptr());
                a.set(ndx, 0);
            }
        }
    }
}

/// `void ArrayBigBlobs::insert(size_t ndx, BinaryData value, bool add_zero_term)`
///
/// # Safety
/// As for [`add`], and the leaf must have at least `ndx` elements.
#[export_name = "_ZN5realm13ArrayBigBlobs6insertEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let leaf = BigBlobs::new(this);
    // SAFETY: same contract.
    unsafe {
        let r = if value.is_null() { 0 } else { leaf.new_blob(value, add_zero_term) };
        leaf.0.insert(ndx, r as i64); // Throws
    }
}

/// `size_t ArrayBigBlobs::count(BinaryData, bool, size_t, size_t) const noexcept`
///
/// # Safety
/// As for [`find_first`].
#[export_name = "_ZNK5realm13ArrayBigBlobs5countENS_10BinaryDataEbmm"]
pub unsafe extern "C" fn count(this: *const u8, value: BinaryData, is_string: u32, begin: usize, end: usize) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_string: bool = is_string as u8 != 0;
    let leaf = BigBlobs::new(this.cast_mut());
    // SAFETY: same contract; the search continues after each match.
    let next = |from| unsafe { leaf.find(value, is_string, from, end) };
    core::iter::successors(next(begin), |i| next(i + 1)).count()
}

/// `size_t ArrayBigBlobs::find_first(BinaryData, bool, size_t, size_t) const noexcept`
///
/// # Safety
/// `this` must be an attached `ArrayBigBlobs`. `end` must be `usize::MAX` or at
/// most its size. `value.data` must be null or readable for `value.size` bytes.
#[export_name = "_ZNK5realm13ArrayBigBlobs10find_firstENS_10BinaryDataEbmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: BinaryData, is_string: u32, begin: usize, end: usize) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_string: bool = is_string as u8 != 0;
    // SAFETY: same contract.
    unsafe { BigBlobs::new(this.cast_mut()).find(value, is_string, begin, end) }.unwrap_or(NPOS)
}

/// The lambda in inline `BPlusTree<int64_t>::insert(size_t, int64_t)`:
/// `leaf->LeafArray::insert(ndx, value); return leaf->size();`
///
/// # Safety
/// `obj` must point to an `i64`, and `node` to an attached leaf of an integer
/// B+-tree with at least `ndx` elements.
unsafe extern "C-unwind" fn insert_int_cb(obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    const _: () = assert!(L::BPlusTreeInt_LeafNode_NODE_BASE == 0);
    // SAFETY: the leaf's array is inside the node object; the rest is the
    // caller's guarantee.
    unsafe {
        let leaf = ArrayPtr(node.add(L::BPlusTreeInt_LeafNode_ARRAY_BASE));
        leaf.insert(ndx, *obj.cast::<i64>());
        leaf.size()
    }
}

/// `IntegerColumn::add(int64_t)` → inline `BPlusTree<int64_t>::insert(npos, v)`.
///
/// # Safety
/// `result` must be an attached `IntegerColumn`.
pub(crate) unsafe fn integer_column_add(result: *mut u8, v: i64) {
    // SAFETY: same contract; `NPOS` means the end.
    unsafe { integer_column_insert(result, NPOS, v) }
}

/// Inline `BPlusTree<int64_t>::insert(n, v)`: `bptree_insert(n, FunctionRef)`
/// then `m_size++`.
///
/// # Safety
/// `result` must be an attached `IntegerColumn`, and `n` at most its size, or
/// `usize::MAX`.
pub(crate) unsafe fn integer_column_insert(result: *mut u8, n: usize, mut v: i64) {
    let func = FunctionRef { obj: (&raw mut v).cast(), call: insert_int_cb as *const u8 };
    // SAFETY: the tree calls the function with its own leaves, while `v` lives.
    unsafe {
        base_bptree_insert(result, n, func);
        *result.add(L::BPlusTreeBase_m_size).cast::<usize>() += 1;
    }
}

/// `void ArrayBigBlobs::find_all(IntegerColumn& result, BinaryData, bool,
/// size_t add_offset, size_t begin, size_t end)`
///
/// # Safety
/// As for [`find_first`]. `result` must be an attached `IntegerColumn` that does
/// not hold this leaf.
#[export_name = "_ZN5realm13ArrayBigBlobs8find_allERNS_13IntegerColumnENS_10BinaryDataEbmmm"]
pub unsafe extern "C-unwind" fn find_all(
    this: *mut u8,
    result: *mut u8,
    value: BinaryData,
    is_string: u32,
    add_offset: usize,
    mut begin: usize,
    end: usize,
) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let is_string: bool = is_string as u8 != 0;
    let leaf = BigBlobs::new(this);
    // SAFETY: same contract; the search continues after each match.
    unsafe {
        while let Some(ndx) = leaf.find(value, is_string, begin, end) {
            integer_column_add(result, (add_offset + ndx) as i64);
            begin = ndx + 1;
        }
    }
}

/// `void ArrayBigBlobs::verify() const`: empty without REALM_DEBUG.
#[export_name = "_ZNK5realm13ArrayBigBlobs6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}
