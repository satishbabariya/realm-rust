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

use crate::abi::array::{
    get_size_from_header, memmove, translate, ArrayPtr, StackArray,
};
use crate::abi::layout as L;

/// `ArrayBlob::max_binary_size` = 0xFFFFF8 - header_size.
const MAX_BINARY_SIZE: usize = L::ArrayBlob_max_binary_size;
const _: () = assert!(MAX_BINARY_SIZE == 0xFFFFF8 - 8);
const _: () = assert!(L::ArrayBlob_SIZE == L::Array_SIZE);

/// `realm::BinaryData` — `{const char* m_data; size_t m_size}`, returned in
/// `rax:rdx`.
#[repr(C)]
pub struct BinaryData {
    pub data: *const u8,
    pub size: usize,
}
const _: () = assert!(core::mem::size_of::<BinaryData>() == L::BinaryData_SIZE);

/// The `""` in `return {"", 0};` — any non-null pointer; callers only look at
/// `is_null()` (pointer == nullptr) and the zero size.
static EMPTY: [u8; 1] = [0];

extern "C" {
    #[link_name = "_ZTVN5realm9ArrayBlobE"]
    static ARRAY_BLOB_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ArrayE"]
    static ARRAY_VTABLE: [*const u8; 0];
}

/// Address points of `vtable for ArrayBlob` / `vtable for Array`: +16 for the
/// primary (Node) group, +0x50 for the ArrayParent group. Both vtables have the
/// same shape (oracle object relocations: 8 primary slots, offset-to-top -56).
const VT_PRIMARY: usize = 0x10;
const VT_PARENT: usize = 0x50;

pub(crate) unsafe fn stack_array_blob(alloc: *const u8) -> StackArray {
    let vt = (&raw const ARRAY_BLOB_VTABLE).cast::<u8>();
    StackArray::new(vt.add(VT_PRIMARY), vt.add(VT_PARENT), alloc)
}

unsafe fn stack_array(alloc: *const u8) -> StackArray {
    let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
    StackArray::new(vt.add(VT_PRIMARY), vt.add(VT_PARENT), alloc)
}

/// `ArrayBlob::create()` (inline): `create_array(0, alloc)` =
/// `Array::create(type_Normal, false, wtype_Ignore, 0, 0, alloc)`, then attach.
pub(crate) unsafe fn blob_create(a: ArrayPtr) {
    let mem = crate::abi::array::create_static(
        L::NodeHeader_type_Normal,
        false,
        L::NodeHeader_wtype_Ignore,
        0,
        0,
        a.alloc_ptr(),
    );
    a.init_from_mem(mem);
}

/// `ArrayBlob::add(const char*, size_t, bool)` (inline) →
/// `replace(m_size, m_size, ...)`.
pub(crate) unsafe fn blob_add(a: ArrayPtr, data: *const u8, data_size: usize, add_zero_term: bool) -> usize {
    let sz = a.size();
    replace(a.0, sz, sz, data, data_size, (add_zero_term) as u32)
}

/// `BinaryData ArrayBlob::get_at(size_t& pos) const noexcept`
#[export_name = "_ZNK5realm9ArrayBlob6get_atERm"]
pub unsafe extern "C" fn get_at(this: *mut u8, pos: *mut usize) -> BinaryData {
    let a = ArrayPtr(this);
    let mut offset = *pos;
    if a.get_context_flag() {
        let mut ndx = 0usize;
        let mut current_size = get_size_from_header(translate(a.alloc_ptr(), a.get_as_ref(ndx)));

        // Find the blob to start from
        while offset >= current_size {
            ndx += 1;
            if ndx >= a.size() {
                *pos = 0;
                return BinaryData { data: EMPTY.as_ptr(), size: 0 };
            }
            offset -= current_size;
            current_size = get_size_from_header(translate(a.alloc_ptr(), a.get_as_ref(ndx)));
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
            BinaryData { data: EMPTY.as_ptr(), size: 0 }
        }
    }
}

/// `ref_type Array::blob_replace(size_t begin, size_t end, const char* data,
/// size_t data_size, bool add_zero_term)` — defined in this TU although it is an
/// `Array` member.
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
    // The context flag indicates if the array contains references to blobs
    // holding the actual data.
    let sz = a.blob_size();

    if begin == sz && end == sz {
        // Append
        // We might have room for more data in the last node
        let mut last = stack_array_blob(a.alloc_ptr());
        let last_node = last.ptr();
        last_node.init_from_ref(a.get_as_ref(a.size() - 1));
        last_node.set_parent(a.as_array_parent(), a.size() - 1);

        let space_left = MAX_BINARY_SIZE - last_node.size();
        let size_to_copy = core::cmp::min(space_left, data_size);
        blob_add(last_node, data, size_to_copy, false);
        // Mirrors upstream exactly, including that this wraps when data_size <
        // space_left (size_t arithmetic). Built with overflow-checks, so the wrap
        // must be spelled out or the Rust would abort where the C++ carries on.
        data_size = data_size.wrapping_sub(space_left);
        data = data.wrapping_add(space_left);

        while data_size != 0 {
            // Create new nodes as required
            let size_to_copy = core::cmp::min(MAX_BINARY_SIZE, data_size);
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
    } else if begin == 0 && end == sz {
        // Replace all. Start from scratch
        a.destroy_deep();
        let mut nb = stack_array_blob(a.alloc_ptr());
        let new_blob = nb.ptr();
        blob_create(new_blob); // Throws
        return blob_add(new_blob, data, data_size, add_zero_term); // Throws
    }

    // REALM_UNREACHABLE() — calls util::terminate in every build type.
    extern "C" {
        #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
        fn terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
    }
    let mut empty: [usize; 2] = [0, 0];
    terminate(
        b"Unreachable code\0".as_ptr(),
        b"array_blob.rs\0".as_ptr(),
        line!() as i64,
        &mut empty,
    );
}

/// `ref_type ArrayBlob::replace(size_t begin, size_t end, const char* data,
/// size_t data_size, bool add_zero_term)`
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
    let _sz = a.blob_size(); // only feeds assertions, which release compiles out

    let remove_size = end - begin;
    let add_size = if add_zero_term { data_size + 1 } else { data_size };
    let old_size = a.size();
    let new_size = a.size() - remove_size + add_size;

    // If size of BinaryData is below 'max_binary_size', the data is stored directly
    // in a single ArrayBlob. If more space is needed, the root blob will just contain
    // references to child blobs holding the actual data. Context flag will indicate
    // if blob is split.
    if new_size > MAX_BINARY_SIZE {
        let mut nr = stack_array(a.alloc_ptr());
        let new_root = nr.ptr();
        // Create new array with context flag set
        new_root.create(L::NodeHeader_type_HasRefs, true); // Throws

        // Add current node to the new root
        new_root.add(a.r#ref() as i64);
        return blob_replace(new_root.0, begin, end, data, data_size, (add_zero_term) as u32);
    }

    if remove_size == add_size
        && a.is_read_only()
        && (data_size == 0 || libc_memcmp(a.data().add(begin), data, data_size) == 0)
    {
        return a.r#ref();
    }

    // Reallocate if needed - also updates header
    a.alloc(new_size, 1); // Throws

    let m_data = a.data();
    let mut modify_begin = m_data.add(begin);

    // Resize previous space to fit new data
    // (not needed if we append to end)
    if begin != old_size {
        let old_begin = m_data.add(end);
        let old_end = m_data.add(old_size);
        let n = old_end.offset_from(old_begin) as usize;
        if remove_size < add_size {
            // expand gap: std::copy_backward(old_begin, old_end, new_end)
            let new_end = m_data.add(new_size);
            memmove(new_end.sub(n), old_begin, n);
        } else if add_size < remove_size {
            // shrink gap: safe_copy_n(old_begin, n, new_begin)
            let new_begin = modify_begin.add(add_size);
            memmove(new_begin, old_begin, n);
        }
    }

    // Insert the data
    if data_size != 0 {
        memmove(modify_begin, data, data_size);
    }
    modify_begin = modify_begin.add(data_size);
    if add_zero_term {
        *modify_begin = 0;
    }

    a.r#ref()
}

/// `void ArrayBlob::verify() const` — its body is `#ifdef REALM_DEBUG`; the
/// oracle's object is `endbr64; ret`.
#[export_name = "_ZNK5realm9ArrayBlob6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

unsafe fn libc_memcmp(a: *const u8, b: *const u8, n: usize) -> i32 {
    extern "C" {
        fn memcmp(a: *const u8, b: *const u8, n: usize) -> i32;
    }
    memcmp(a, b, n)
}

/// The two vptrs `ArrayBlob(Allocator&)` stores: (Node group, ArrayParent group).
pub(crate) unsafe fn array_blob_vptrs() -> (*const u8, *const u8) {
    let vt = (&raw const ARRAY_BLOB_VTABLE).cast::<u8>();
    (vt.add(VT_PRIMARY), vt.add(VT_PARENT))
}
