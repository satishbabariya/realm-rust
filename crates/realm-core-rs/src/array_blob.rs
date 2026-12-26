//! Port of `upstream/src/realm/array_blob.cpp`.
//!
//! `ArrayBlob` is a byte array (`wtype_Ignore`, one byte per element) used as the
//! storage behind binary and string leaves. Up to `max_binary_size` (16 MiB - 16)
//! bytes live in one node; beyond that the root becomes a `HasRefs` array with
//! the context flag set, whose children are blobs (`Array::blob_replace`).
//!
//! Every byte `replace` writes is on disk, and so is the decision of when to
//! reallocate (`Array::alloc`, called with the new size).
//!
//! ## Symbols
//!
//! The C++ object was the sole definer of exactly four symbols, all defined here.
//! `ArrayBlob` has no out-of-line virtual function, so its vtable is a weak
//! (COMDAT) symbol every user emits; it is referenced, not defined.
//!
//! `ArrayBlob : public Array` — no offset; `this` is the `Array` subobject.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::slice;

use crate::abi::array::{create_static, get_size_from_header, stack_array, translate, ArrayPtr, StackArray};
use crate::abi::layout as L;
pub use crate::types::BinaryData;

/// `ArrayBlob::max_binary_size` = 0xFFFFF8 - header_size.
const MAX_BINARY_SIZE: usize = L::ArrayBlob_max_binary_size;
const _: () = assert!(MAX_BINARY_SIZE == 0xFFFFF8 - 8);
const _: () = assert!(L::ArrayBlob_SIZE == L::Array_SIZE);

/// The `""` in `return {"", 0};`: any non-null pointer. Callers only look at
/// `is_null()` (pointer == nullptr) and the zero size.
static EMPTY: [u8; 1] = [0];

extern "C" {
    #[link_name = "_ZTVN5realm9ArrayBlobE"]
    static ARRAY_BLOB_VTABLE: [*const u8; 0];
}

/// Address points of `vtable for ArrayBlob`: +16 for the primary (Node) group,
/// +0x50 for the ArrayParent group, as in `vtable for Array` (oracle object
/// relocations: 8 primary slots, offset-to-top -56).
const VT_PRIMARY: usize = 0x10;
const VT_PARENT: usize = 0x50;
const _: () = assert!(L::Array_VT_NODE == VT_PRIMARY && L::Array_VT_PARENT == VT_PARENT);

/// The two vptrs `ArrayBlob(Allocator&)` stores: (Node group, ArrayParent group).
pub(crate) fn array_blob_vptrs() -> (*const u8, *const u8) {
    let vt = (&raw const ARRAY_BLOB_VTABLE).cast::<u8>();
    (vt.wrapping_add(VT_PRIMARY), vt.wrapping_add(VT_PARENT))
}

/// `ArrayBlob blob(alloc);`
///
/// # Safety
/// `alloc` must be a valid allocator for as long as the array is used.
pub(crate) unsafe fn stack_array_blob(alloc: *const u8) -> StackArray {
    let (node, parent) = array_blob_vptrs();
    // SAFETY: these are the address points of `vtable for ArrayBlob`; the caller
    // guarantees the allocator.
    unsafe { StackArray::new(node, parent, alloc) }
}

/// `ArrayBlob::create()` (inline): `create_array(0, alloc)` =
/// `Array::create(type_Normal, false, wtype_Ignore, 0, 0, alloc)`, then attach.
///
/// # Safety
/// Needs a valid array.
pub(crate) unsafe fn blob_create(a: ArrayPtr) {
    // SAFETY: a valid array holds a valid allocator, and the new node is attached
    // while nothing else refers to it.
    unsafe {
        let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Ignore, 0, 0, a.alloc_ptr());
        a.init_from_mem(mem);
    }
}

/// `ArrayBlob::add(const char*, size_t, bool)` (inline) →
/// `replace(m_size, m_size, ...)`.
///
/// # Safety
/// As for [`replace`].
pub(crate) unsafe fn blob_add(a: ArrayPtr, data: *const u8, data_size: usize, add_zero_term: bool) -> usize {
    // SAFETY: same contract; the empty range at the end is inside the blob.
    unsafe {
        let sz = a.size();
        replace(a.0, sz, sz, data, data_size, u32::from(add_zero_term))
    }
}

/// Byte count of child blob `ndx` of a split blob.
///
/// # Safety
/// Needs an attached array of refs with more than `ndx` elements.
unsafe fn child_size(a: ArrayPtr, ndx: usize) -> usize {
    // SAFETY: the element is a valid ref, so it translates to a node header.
    unsafe { get_size_from_header(translate(a.alloc_ptr(), a.get_as_ref(ndx))) }
}

/// `BinaryData ArrayBlob::get_at(size_t& pos) const noexcept`: the bytes from
/// `*pos` to the end of the node that holds them. Moves `*pos` to the next node,
/// or to 0 after the last one.
///
/// # Safety
/// `this` must be an attached `ArrayBlob` and `pos` valid for reads and writes.
#[export_name = "_ZNK5realm9ArrayBlob6get_atERm"]
pub unsafe extern "C" fn get_at(this: *mut u8, pos: *mut usize) -> BinaryData {
    const END: BinaryData = BinaryData { data: &raw const EMPTY as *const u8, size: 0 };
    let a = ArrayPtr(this);
    // SAFETY: the caller guarantees `pos`, and nothing else uses it meanwhile.
    let pos = unsafe { &mut *pos };
    let mut offset = *pos;
    // SAFETY: the array is attached. With the context flag its elements are refs
    // to blobs, and `ndx` stays below its size. `offset` is checked against the
    // size of the node it points into.
    unsafe {
        if a.get_context_flag() {
            let mut ndx = 0usize;
            let mut current_size = child_size(a, ndx);

            // Find the blob to start from
            while offset >= current_size {
                ndx += 1;
                if ndx >= a.size() {
                    *pos = 0;
                    return END;
                }
                offset -= current_size;
                current_size = child_size(a, ndx);
            }

            let mut blob = stack_array_blob(a.alloc_ptr());
            let b = blob.ptr();
            b.init_from_ref(a.get_as_ref(ndx));
            ndx += 1;
            let sz = current_size - offset;

            // Check if we are at last blob
            *pos = if ndx >= a.size() { 0 } else { *pos + sz };

            BinaryData { data: b.data().add(offset), size: sz }
        } else {
            // All data is in this array
            *pos = 0;
            if offset < a.size() {
                BinaryData { data: a.data().add(offset), size: a.size() - offset }
            } else {
                END
            }
        }
    }
}

/// `ref_type Array::blob_replace(size_t begin, size_t end, const char* data,
/// size_t data_size, bool add_zero_term)`: [`replace`] for a split blob. It is
/// defined in this TU although it is an `Array` member. Only an append and a
/// replacement of the whole blob are supported, as in C++.
///
/// # Safety
/// `this` must be an attached array of refs to blobs, with the context flag set
/// and a valid or null parent. `data` must be readable for `data_size` bytes and
/// must not point into this blob.
#[export_name = "_ZN5realm5Array12blob_replaceEmmPKcmb"]
pub unsafe extern "C-unwind" fn blob_replace(
    this: *mut u8,
    begin: usize,
    end: usize,
    mut data: *const u8,
    mut data_size: usize,
    add_zero_term: u32,
) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let a = ArrayPtr(this);
    // SAFETY: the array is attached and its elements are refs to blobs.
    let sz = unsafe { a.blob_size() };

    if begin == sz && end == sz {
        // Append
        // SAFETY: a split blob has at least one child. `last` and `nb` are
        // constructed before use and stay in place. Each copy takes at most the
        // bytes of `data` that are left.
        unsafe {
            // We might have room for more data in the last node
            let mut last = stack_array_blob(a.alloc_ptr());
            let last_node = last.ptr();
            last_node.init_from_ref(a.get_as_ref(a.size() - 1));
            last_node.set_parent(a.as_array_parent(), a.size() - 1);

            let space_left = MAX_BINARY_SIZE - last_node.size();
            let size_to_copy = space_left.min(data_size);
            blob_add(last_node, data, size_to_copy, false);
            // As in C++, this wraps when data_size < space_left (size_t
            // arithmetic). The crate traps on overflow, so the wrap is spelled out.
            data_size = data_size.wrapping_sub(space_left);
            data = data.wrapping_add(space_left);

            while data_size != 0 {
                // Create new nodes as required
                let size_to_copy = MAX_BINARY_SIZE.min(data_size);
                let mut nb = stack_array_blob(a.alloc_ptr());
                let new_blob = nb.ptr();
                blob_create(new_blob); // Throws

                // Copy data
                let r = blob_add(new_blob, data, size_to_copy, false);
                // Add new node in hosting node
                a.add(r as i64);

                data_size -= size_to_copy;
                data = data.add(size_to_copy);
            }
            return a.r#ref();
        }
    } else if begin == 0 && end == sz {
        // Replace all. Start from scratch
        // SAFETY: the old nodes are not used after `destroy_deep`, which keeps the
        // allocator; the caller guarantees `data`.
        unsafe {
            a.destroy_deep();
            let mut nb = stack_array_blob(a.alloc_ptr());
            let new_blob = nb.ptr();
            blob_create(new_blob); // Throws
            return blob_add(new_blob, data, data_size, add_zero_term); // Throws
        }
    }

    // REALM_UNREACHABLE() calls util::terminate in every build type.
    let mut empty: [usize; 2] = [0, 0];
    // SAFETY: both strings end with a zero byte, and the info list is empty.
    unsafe {
        crate::terminate::terminate(
            c"Unreachable code".as_ptr().cast(),
            c"array_blob.rs".as_ptr().cast(),
            line!() as i64,
            &mut empty,
        )
    }
}

/// `ref_type ArrayBlob::replace(size_t begin, size_t end, const char* data,
/// size_t data_size, bool add_zero_term)`: replace the bytes `begin..end`.
/// Returns the blob's ref, which changes when the blob is moved or split.
///
/// # Safety
/// `this` must be an attached `ArrayBlob` with a valid or null parent, and
/// `begin <= end` must be inside it. `data` must be readable for `data_size`
/// bytes, or `data_size` 0, and must stay readable when the node is reallocated.
#[export_name = "_ZN5realm9ArrayBlob7replaceEmmPKcmb"]
pub unsafe extern "C-unwind" fn replace(
    this: *mut u8,
    begin: usize,
    end: usize,
    data: *const u8,
    data_size: usize,
    add_zero_term: u32,
) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let a = ArrayPtr(this);

    let remove_size = end - begin;
    let add_size = data_size + usize::from(add_zero_term);
    // SAFETY: the array is attached.
    let old_size = unsafe { a.size() };
    let new_size = old_size - remove_size + add_size;

    // If size of BinaryData is below 'max_binary_size', the data is stored directly
    // in a single ArrayBlob. If more space is needed, the root blob will just contain
    // references to child blobs holding the actual data. Context flag will indicate
    // if blob is split.
    if new_size > MAX_BINARY_SIZE {
        // SAFETY: the new root is constructed and attached before use, and holds
        // this blob as its only child.
        unsafe {
            let mut nr = stack_array(a.alloc_ptr());
            let new_root = nr.ptr();
            // Create new array with context flag set
            new_root.create(L::NodeHeader_type_HasRefs, true); // Throws

            // Add current node to the new root
            new_root.add(a.r#ref() as i64);
            return blob_replace(new_root.0, begin, end, data, data_size, u32::from(add_zero_term));
        }
    }

    // SAFETY: `begin + data_size <= end` here, so both ranges are readable; no
    // slice is made from a null `data`.
    let unchanged = || unsafe {
        data_size == 0
            || slice::from_raw_parts(a.data().add(begin), data_size) == slice::from_raw_parts(data, data_size)
    };
    // SAFETY: the array is attached.
    unsafe {
        if remove_size == add_size && a.is_read_only() && unchanged() {
            return a.r#ref();
        }

        // Reallocate if needed - also updates header
        a.alloc(new_size, 1); // Throws
    }

    // Move the bytes after the gap (none if we append to the end).
    // SAFETY: `alloc` made the array writable, and the borrow ends here.
    let payload = unsafe { a.payload_mut() };
    if begin != old_size && remove_size != add_size {
        payload.copy_within(end..old_size, begin + add_size);
    }

    // SAFETY: the gap is inside the payload. `data` is copied through raw
    // pointers, and before the terminator is written, because C++ allows it to
    // overlap the blob.
    unsafe {
        let gap = a.data().add(begin);
        if data_size != 0 {
            core::ptr::copy(data, gap, data_size);
        }
        if add_zero_term {
            *gap.add(data_size) = 0;
        }
        a.r#ref()
    }
}

/// `void ArrayBlob::verify() const`: its body is `#ifdef REALM_DEBUG`; the
/// oracle's object is `endbr64; ret`.
#[export_name = "_ZNK5realm9ArrayBlob6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}
