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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ops::Range;
use core::slice;

use crate::abi::array::{
    construct_array_at, create_static, stack_array, translate, ArrayPtr, MemRef, ARRAY_VTABLE, HEADER_SIZE,
};
use crate::abi::layout as L;
use crate::array::{get_from_header, get_two};
use crate::array_binary::blob_classes::small_rtti;
use crate::array_blob::{self, BinaryData};
pub use crate::types::StringData;

const _: () = {
    assert!(L::ArraySmallBlobs_SIZE == 4 * L::Array_SIZE);
    assert!(L::ArraySmallBlobs_m_offsets == L::Array_SIZE);
    assert!(L::ArraySmallBlobs_m_blob == 2 * L::Array_SIZE);
    assert!(L::ArraySmallBlobs_m_nulls == 3 * L::Array_SIZE);
};

/// A C++ `ArraySmallBlobs`: handles to the root and its three child accessors.
///
/// It is **attached** when all four arrays are, which `init_from_mem` does. The
/// three children then hold: one end offset per element, in ascending order; the
/// bytes up to the last offset; and one null flag per element. The functions
/// below that need an attached leaf rely on this.
#[derive(Clone, Copy)]
pub(crate) struct SmallBlobs {
    pub(crate) root: ArrayPtr,
    offsets: ArrayPtr,
    blob: ArrayPtr,
    nulls: ArrayPtr,
}

impl SmallBlobs {
    /// The four accessors of the object at `this`. Reads nothing.
    pub(crate) fn new(this: *mut u8) -> Self {
        let part = |ofs| ArrayPtr(this.wrapping_add(ofs));
        SmallBlobs {
            root: ArrayPtr(this),
            offsets: part(L::ArraySmallBlobs_m_offsets),
            blob: part(L::ArraySmallBlobs_m_blob),
            nulls: part(L::ArraySmallBlobs_m_nulls),
        }
    }

    /// Where element `ndx` starts: the end of the one before it.
    ///
    /// # Safety
    /// Needs an attached leaf with at least `ndx` elements.
    unsafe fn start(self, ndx: usize) -> usize {
        // SAFETY: `ndx - 1` is an element.
        if ndx == 0 { 0 } else { unsafe { self.offsets.get(ndx - 1) as usize } }
    }

    /// The bytes of element `ndx` in the blob.
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    unsafe fn range(self, ndx: usize) -> Range<usize> {
        // SAFETY: same contract.
        unsafe { self.start(ndx)..self.offsets.get(ndx) as usize }
    }

    /// Put `value` in place of the bytes in `range`.
    ///
    /// # Safety
    /// Needs an attached leaf with a valid or null parent; `range` must be inside
    /// the blob. `value` is as for [`array_blob::replace`].
    unsafe fn replace_bytes(self, range: Range<usize>, value: BinaryData, add_zero_term: bool) {
        // SAFETY: same contract.
        unsafe {
            array_blob::replace(self.blob.0, range.start, range.end, value.data, value.size, u32::from(add_zero_term));
        }
    }

    /// `m_offsets.adjust(begin, m_offsets.size(), diff)`: shift the end of every
    /// element from `begin` on. Writes nothing when `diff` is 0, as in C++.
    ///
    /// # Safety
    /// Needs an attached leaf with a valid or null parent and at least `begin`
    /// elements.
    unsafe fn shift_offsets(self, begin: usize, diff: i64) {
        if diff == 0 {
            return;
        }
        // SAFETY: every index is below the size, which `set` does not change.
        unsafe {
            for i in begin..self.offsets.size() {
                // Signed overflow wraps in the oracle; the crate traps on it.
                self.offsets.set(i, self.offsets.get(i).wrapping_add(diff));
            }
        }
    }
}

// The header-inline members of `ArraySmallBlobs`.
impl SmallBlobs {
    /// `new (p) ArraySmallBlobs(alloc)`: the `Array` base and the three child
    /// accessors, with `this` as their parent.
    ///
    /// # Safety
    /// `p` must be writable for `ArraySmallBlobs_SIZE` bytes and aligned to 8.
    /// `alloc` must be a valid allocator for as long as the leaf is used.
    pub(crate) unsafe fn construct_at(p: *mut u8, alloc: *const u8) -> Self {
        let leaf = SmallBlobs::new(p);
        let vt = (&raw const small_rtti::VTABLE).cast::<u8>();
        let array_vt = (&raw const ARRAY_VTABLE).cast::<u8>();
        let array = (array_vt.wrapping_add(L::Array_VT_NODE), array_vt.wrapping_add(L::Array_VT_PARENT));
        let small = (vt.wrapping_add(L::ArraySmallBlobs_VT_NODE), vt.wrapping_add(L::ArraySmallBlobs_VT_PARENT));
        // SAFETY: the four arrays fill the object, and each gets the vtable of its
        // class. The parent is the object they are in.
        unsafe {
            for (a, (node, parent)) in [
                (leaf.root, small),
                (leaf.offsets, array),
                (leaf.blob, array_blob::array_blob_vptrs()),
                (leaf.nulls, array),
            ] {
                construct_array_at(a.0, node, parent, alloc);
            }
            let parent = leaf.root.as_array_parent();
            leaf.offsets.set_parent(parent, 0);
            leaf.blob.set_parent(parent, 1);
            leaf.nulls.set_parent(parent, 2);
        }
        leaf
    }

    /// `ArraySmallBlobs::create()`
    ///
    /// # Safety
    /// Needs a constructed leaf.
    pub(crate) unsafe fn create(self) {
        // SAFETY: a constructed leaf has a valid allocator, and `create_array`
        // returns the root of a new leaf in it.
        unsafe {
            let mem = create_array(0, self.root.alloc_ptr(), BinaryData::NULL); // Throws
            init_from_mem(self.root.0, mem);
        }
    }

    /// `ArraySmallBlobs::size()`
    ///
    /// # Safety
    /// Needs an attached leaf.
    pub(crate) unsafe fn size(self) -> usize {
        // SAFETY: same contract.
        unsafe { self.offsets.size() }
    }

    /// `ArraySmallBlobs::is_null(size_t)`
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    pub(crate) unsafe fn is_null(self, ndx: usize) -> bool {
        // SAFETY: same contract.
        unsafe { self.nulls.get(ndx) != 0 }
    }

    /// `ArraySmallBlobs::get(size_t)`. The result points into the blob, so it is
    /// valid until the leaf changes.
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    pub(crate) unsafe fn get(self, ndx: usize) -> BinaryData {
        // SAFETY: the element's range is inside the blob.
        unsafe {
            if self.is_null(ndx) {
                return BinaryData::NULL;
            }
            let r = self.range(ndx);
            BinaryData { data: self.blob.data().add(r.start), size: r.end - r.start }
        }
    }

    /// `ArraySmallBlobs::truncate(size_t)`
    ///
    /// # Safety
    /// Needs an attached leaf with a valid or null parent and at least `new_size`
    /// elements.
    pub(crate) unsafe fn truncate(self, new_size: usize) {
        // SAFETY: same contract; the last kept element ends at `sz` in the blob.
        unsafe {
            let sz = self.start(new_size);
            self.offsets.truncate(new_size);
            self.blob.truncate(sz);
            self.nulls.truncate(new_size);
        }
    }

    /// `ArraySmallBlobs::clear()`: each child `Array::clear()` → `truncate(0)`.
    ///
    /// # Safety
    /// Needs an attached leaf with a valid or null parent.
    pub(crate) unsafe fn clear(self) {
        // SAFETY: same contract. The order decides the order of allocations.
        unsafe {
            self.blob.truncate(0);
            self.offsets.truncate(0);
            self.nulls.truncate(0);
        }
    }

    /// `ArraySmallBlobs::destroy()`: free the four nodes.
    ///
    /// # Safety
    /// Needs an attached leaf. Nothing may use its nodes after this call.
    pub(crate) unsafe fn destroy(self) {
        // SAFETY: same contract. The order decides which free blocks are reused.
        unsafe {
            self.blob.destroy();
            self.offsets.destroy();
            self.nulls.destroy();
            self.root.destroy();
        }
    }
}

/// How many bytes `value` takes in the blob.
fn stored_size(value: &BinaryData, add_zero_term: bool) -> usize {
    value.size + usize::from(add_zero_term)
}

// --- exported -------------------------------------------------------------

/// `void ArraySmallBlobs::init_from_mem(MemRef) noexcept`
///
/// # Safety
/// `this` must be a constructed `ArraySmallBlobs`, and `mem` the root of a
/// small-blobs leaf that its allocator can translate.
#[export_name = "_ZN5realm15ArraySmallBlobs13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    let leaf = SmallBlobs::new(this);
    // SAFETY: the root of such a leaf holds three valid refs.
    unsafe {
        leaf.root.init_from_mem(mem);
        let refs = [0, 1, 2].map(|i| leaf.root.get_as_ref(i));

        leaf.offsets.init_from_ref(refs[0]);
        leaf.blob.init_from_ref(refs[1]);
        leaf.nulls.init_from_ref(refs[2]);
    }
}

/// `void ArraySmallBlobs::add(BinaryData value, bool add_zero_term)`
///
/// # Safety
/// `this` must be an attached `ArraySmallBlobs` with a valid or null parent.
/// `value` is as for [`array_blob::replace`].
#[export_name = "_ZN5realm15ArraySmallBlobs3addENS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let leaf = SmallBlobs::new(this);
    // SAFETY: the leaf is attached, and the empty range is at the blob's end.
    unsafe {
        let sz = leaf.blob.size();
        leaf.replace_bytes(sz..sz, value, add_zero_term);
        let end = leaf.start(leaf.offsets.size()) + stored_size(&value, add_zero_term);
        leaf.offsets.add(end as i64);
        leaf.nulls.add(value.is_null() as i64);
    }
}

/// `void ArraySmallBlobs::set(size_t ndx, BinaryData value, bool add_zero_term)`
///
/// # Safety
/// As for [`add`], and the leaf must have more than `ndx` elements.
#[export_name = "_ZN5realm15ArraySmallBlobs3setEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let leaf = SmallBlobs::new(this);
    // SAFETY: the leaf is attached and has element `ndx`.
    unsafe {
        let old = leaf.range(ndx);
        let new_end = old.start + stored_size(&value, add_zero_term);
        let diff = new_end.wrapping_sub(old.end) as i64;
        leaf.replace_bytes(old, value, add_zero_term);
        leaf.shift_offsets(ndx, diff);
        leaf.nulls.set(ndx, value.is_null() as i64);
    }
}

/// `void ArraySmallBlobs::insert(size_t ndx, BinaryData value, bool add_zero_term)`
///
/// # Safety
/// As for [`add`], and the leaf must have at least `ndx` elements.
#[export_name = "_ZN5realm15ArraySmallBlobs6insertEmNS_10BinaryDataEb"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: BinaryData, add_zero_term: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let add_zero_term: bool = add_zero_term as u8 != 0;
    let leaf = SmallBlobs::new(this);
    // SAFETY: the leaf is attached; after the insert it has element `ndx`.
    unsafe {
        let pos = leaf.start(ndx);
        // ArrayBlob::insert(pos, ...) → replace(pos, pos, ...)
        leaf.replace_bytes(pos..pos, value, add_zero_term);

        let stored = stored_size(&value, add_zero_term);
        leaf.offsets.insert(ndx, (pos + stored) as i64);
        leaf.shift_offsets(ndx + 1, stored as i64);
        leaf.nulls.insert(ndx, value.is_null() as i64);
    }
}

/// `void ArraySmallBlobs::erase(size_t ndx)`
///
/// # Safety
/// `this` must be an attached `ArraySmallBlobs` with a valid or null parent and
/// more than `ndx` elements.
#[export_name = "_ZN5realm15ArraySmallBlobs5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let leaf = SmallBlobs::new(this);
    // SAFETY: the leaf is attached and has element `ndx`.
    unsafe {
        let old = leaf.range(ndx);
        let diff = old.start.wrapping_sub(old.end) as i64;
        // ArrayBlob::erase(start, end) → replace(start, end, nullptr, 0)
        leaf.replace_bytes(old, BinaryData::NULL, false);
        leaf.offsets.erase(ndx);
        leaf.shift_offsets(ndx, diff);
        leaf.nulls.erase(ndx);
    }
}

/// `static BinaryData ArraySmallBlobs::get(const char* header, size_t ndx,
/// Allocator&) noexcept`: reads the leaf without attaching any accessor.
///
/// # Safety
/// `header` must be the root node of a small-blobs leaf with more than `ndx`
/// elements, in memory that `alloc`, a valid allocator, manages.
#[export_name = "_ZN5realm15ArraySmallBlobs3getEPKcmRNS_9AllocatorE"]
pub unsafe extern "C" fn get_static(header: *const u8, ndx: usize, alloc: *const u8) -> BinaryData {
    // SAFETY: the root holds the refs of the offsets, the blob and the nulls; the
    // offsets are positions inside the blob.
    unsafe {
        let nulls_header = translate(alloc, get_from_header(header, 2) as usize);
        if get_from_header(nulls_header, ndx) != 0 {
            return BinaryData::NULL;
        }

        let refs = get_two(header, 0);
        let offsets_header = translate(alloc, refs.first as usize);
        let blob_header = translate(alloc, refs.second as usize);
        let (begin, end) = if ndx != 0 {
            let p = get_two(offsets_header, ndx - 1);
            (p.first as usize, p.second as usize)
        } else {
            (0, get_from_header(offsets_header, ndx) as usize)
        };
        // ArrayBlob::get(header, pos) = get_data_from_header(header) + pos
        BinaryData { data: blob_header.add(HEADER_SIZE).add(begin), size: end - begin }
    }
}

/// `static MemRef ArraySmallBlobs::create_array(size_t size, Allocator&,
/// BinaryData values)`. The three children are created, and so allocated, in
/// slot order; the destroy guards only act on a throw, which aborts here.
///
/// # Safety
/// `alloc` must be a valid allocator. `values` is only compared with null.
#[export_name = "_ZN5realm15ArraySmallBlobs12create_arrayEmRNS_9AllocatorENS_10BinaryDataE"]
pub unsafe extern "C-unwind" fn create_array(size: usize, alloc: *const u8, values: BinaryData) -> MemRef {
    let is_null = values.is_null() as i64;
    // SAFETY: `top` is constructed and attached before use and stays in place.
    unsafe {
        let mut t = stack_array(alloc);
        let top = t.ptr();
        top.create(L::NodeHeader_type_HasRefs, false); // Throws

        // Always create a m_nulls array, regardless if its column is marked as nullable or not.
        for (wtype, size, value) in [
            (L::NodeHeader_wtype_Bits, size, 0),
            (L::NodeHeader_wtype_Ignore, 0, 0),
            (L::NodeHeader_wtype_Bits, size, is_null),
        ] {
            let mem = create_static(L::NodeHeader_type_Normal, false, wtype, size, value, alloc); // Throws
            top.add(mem.r#ref as i64); // Throws
        }

        top.get_mem()
    }
}

/// `size_t ArraySmallBlobs::find_first(BinaryData value, bool is_string,
/// size_t begin, size_t end) const noexcept`
///
/// # Safety
/// `this` must be an attached `ArraySmallBlobs`. `end` must be `usize::MAX` or at
/// most its size, and `begin` at most `end`. `value.data` must be null or readable
/// for `value.size` bytes.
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
    let leaf = SmallBlobs::new(this);
    // SAFETY: the leaf is attached, and every index is below `end`. An element's
    // bytes are inside the blob, and its size is checked before they are compared.
    let found = unsafe {
        if end == usize::MAX {
            end = leaf.offsets.size(); // ArraySmallBlobs::size()
        }

        if value.is_null() {
            (begin..end).find(|&i| leaf.nulls.get(i) != 0)
        } else {
            let value = slice::from_raw_parts(value.data, value.size);
            // When strings are stored as blobs, they are always zero-terminated
            // but the value we get as input might not be.
            let full_size = value.len() + usize::from(is_string);

            let mut start = leaf.start(begin);
            (begin..end).find(|&i| {
                let ofs = core::mem::replace(&mut start, leaf.offsets.get(i) as usize);
                leaf.nulls.get(i) == 0
                    && start.wrapping_sub(ofs) == full_size
                    && slice::from_raw_parts(leaf.blob.data().add(ofs), value.len()) == value
            })
        }
    };
    found.unwrap_or(usize::MAX) // not_found
}

/// `StringData ArraySmallBlobs::get_string_legacy(size_t ndx) const`
///
/// # Safety
/// `this` must be an attached `ArraySmallBlobs` with more than `ndx` elements,
/// all of them strings. Before file format 10 the root may lack the nulls.
#[export_name = "_ZNK5realm15ArraySmallBlobs17get_string_legacyEm"]
pub unsafe extern "C" fn get_string_legacy(this: *mut u8, ndx: usize) -> StringData {
    let leaf = SmallBlobs::new(this);
    // SAFETY: the leaf is attached and has element `ndx`. The nulls are only read
    // when the root has them.
    unsafe {
        // In file format versions prior to 10 a true value means that the element is not null
        if leaf.root.size() == 3 && leaf.nulls.get(ndx) == 0 {
            return StringData { data: core::ptr::null(), size: 0 };
        }
        let r = leaf.range(ndx);
        // The last byte is the terminator.
        StringData { data: leaf.blob.data().add(r.start), size: r.len() - 1 }
    }
}
