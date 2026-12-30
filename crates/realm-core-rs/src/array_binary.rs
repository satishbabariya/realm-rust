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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of, MaybeUninit};

use crate::abi::array::{header_at, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_blob::BinaryData;
use crate::array_blobs_big::{self as big, BigBlobs};
use crate::array_blobs_small::{self as small, SmallBlobs};
use crate::types::Mixed;

/// `ArrayBinary::small_blob_max_size`
const SMALL_BLOB_MAX_SIZE: usize = 64;

/// `type_Binary` (4) + 1, the `Mixed::m_type` of a non-null binary.
const MIXED_TYPE_BINARY: u32 = 5;

/// The `add_zero_term`/`is_string` argument of the blob leaves: binaries are
/// stored without a terminator.
const NO_ZERO_TERM: u32 = 0;


/// The C++ object.
///
/// Below, `this` is **constructed** when the constructor has run on it, and
/// **attached** when `create` or an `init_from_*` has also run. In both cases
/// `arr` points to `storage`, which holds a leaf accessor of the kind that
/// `is_big` says. A changing function also needs a valid or null parent.
#[repr(C)]
struct Repr {
    /// The vptr of `ArrayPayload` in C++.
    _vptr: usize,
    alloc: *const u8,
    arr: *mut u8,
    storage: MaybeUninit<[u64; 56]>,
    is_big: u8,
}

const _: () = {
    assert!(size_of::<Repr>() == L::ArrayBinary_SIZE);
    assert!(offset_of!(Repr, alloc) == L::ArrayBinary_m_alloc);
    assert!(offset_of!(Repr, arr) == L::ArrayBinary_m_arr);
    assert!(offset_of!(Repr, storage) == L::ArrayBinary_m_storage);
    assert!(offset_of!(Repr, is_big) == L::ArrayBinary_m_is_big);
    assert!(L::ArraySmallBlobs_SIZE <= size_of::<[u64; 56]>());
    assert!(L::ArrayBigBlobs_SIZE <= size_of::<[u64; 56]>());
};

/// The leaf accessor in `m_storage`.
#[derive(Clone, Copy)]
enum Leaf {
    Small(SmallBlobs),
    Big(BigBlobs),
}

impl Leaf {
    /// # Safety
    /// `this` must be constructed.
    unsafe fn of(this: *const u8) -> Leaf {
        let this = this.cast::<Repr>();
        // SAFETY: the constructor set both fields.
        let (arr, is_big) = unsafe { ((*this).arr, (*this).is_big != 0) };
        if is_big {
            Leaf::Big(BigBlobs::new(arr))
        } else {
            Leaf::Small(SmallBlobs::new(arr))
        }
    }

    /// The leaf's root array.
    fn root(self) -> ArrayPtr {
        match self {
            Leaf::Small(leaf) => leaf.root,
            Leaf::Big(leaf) => leaf.0,
        }
    }
}

/// Construct a big or small leaf accessor in `m_storage`, over the old one.
///
/// # Safety
/// `this` must have its allocator set. The accessor in `m_storage` is gone after
/// this call.
unsafe fn construct_leaf(this: *mut u8, is_big: bool) -> Leaf {
    let this = this.cast::<Repr>();
    // SAFETY: `storage` has room for either accessor and is aligned to 8. The
    // accessors have trivial destructors, so the old one can be overwritten.
    unsafe {
        let storage = (&raw mut (*this).storage).cast::<u8>();
        (*this).is_big = u8::from(is_big);
        if is_big {
            Leaf::Big(BigBlobs::construct_at(storage, (*this).alloc, true))
        } else {
            Leaf::Small(SmallBlobs::construct_at(storage, (*this).alloc))
        }
    }
}

// --- exported -----------------------------------------------------------------

/// `ArrayBinary::ArrayBinary(Allocator&)`
///
/// # Safety
/// `this` must be writable for `ArrayBinary_SIZE` bytes and aligned to 8.
/// `alloc` must be a valid allocator for as long as the object is used.
pub unsafe extern "C" fn ctor_c2(this: *mut u8, alloc: *const u8) {
    let repr = this.cast::<Repr>();
    // SAFETY: the caller guarantees the memory; the allocator is set before the
    // leaf accessor needs it.
    unsafe {
        (*repr)._vptr = 0;
        (*repr).alloc = alloc;
        (*repr).arr = construct_leaf(this, false).root().0;
    }
}

/// The complete-object constructor.
///
/// # Safety
/// As for [`ctor_c2`].
pub unsafe extern "C" fn ctor_c1(this: *mut u8, alloc: *const u8) {
    // SAFETY: same contract.
    unsafe { ctor_c2(this, alloc) }
}

/// `void ArrayBinary::create()`
///
/// # Safety
/// `this` must be constructed and not yet attached.
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    // SAFETY: the constructor made a small leaf, which is what C++ assumes too.
    unsafe { SmallBlobs::new((*this.cast::<Repr>()).arr).create() }
}

/// `void ArrayBinary::init_from_mem(MemRef) noexcept`
///
/// # Safety
/// `this` must be constructed. `mem` must be the root of a binary leaf in its
/// allocator.
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    // SAFETY: the context flag says which kind of leaf `mem` is. The parent is
    // read before the accessor that holds it is overwritten.
    unsafe {
        let old = Leaf::of(this).root();
        let (parent, ndx_in_parent) = (old.parent(), old.ndx_in_parent());

        let leaf = construct_leaf(this, header_at(mem.addr).context_flag());
        match leaf {
            Leaf::Small(leaf) => small::init_from_mem(leaf.root.0, mem),
            Leaf::Big(leaf) => leaf.0.init_from_mem(mem),
        }
        leaf.root().set_parent(parent, ndx_in_parent);
    }
}

/// `void ArrayBinary::init_from_ref(ref_type) noexcept override` (inline; this
/// object's weak copy is the only one).
///
/// # Safety
/// `this` must be constructed. `ref` must be a binary leaf in its allocator.
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    // SAFETY: same contract.
    unsafe {
        let addr = translate((*this.cast::<Repr>()).alloc, r#ref);
        init_from_mem(this, MemRef { addr, r#ref });
    }
}

/// `void ArrayBinary::init_from_parent()`
///
/// # Safety
/// `this` must be constructed and have a parent that holds the ref of a binary
/// leaf.
pub unsafe extern "C" fn init_from_parent(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { init_from_ref(this, Leaf::of(this).root().get_ref_from_parent()) }
}

/// `size_t ArrayBinary::size() const`
///
/// # Safety
/// `this` must be attached.
pub unsafe extern "C" fn size(this: *const u8) -> usize {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(leaf) => leaf.size(),
            Leaf::Big(leaf) => leaf.0.size(),
        }
    }
}

/// Make the leaf big if a value of `value_size` bytes needs that, and return
/// whether it is big, with the leaf itself.
///
/// # Safety
/// `this` must be attached.
unsafe fn upgraded_leaf(this: *mut u8, value_size: usize) -> (bool, Leaf) {
    // SAFETY: the new leaf is complete before the old one is destroyed, and the
    // old accessor is not used after `construct_leaf` overwrites it. The order of
    // the calls decides where each node is allocated.
    unsafe {
        let old = match Leaf::of(this) {
            leaf @ Leaf::Big(_) => return (true, leaf),
            leaf @ Leaf::Small(_) if value_size <= SMALL_BLOB_MAX_SIZE => return (false, leaf),
            Leaf::Small(leaf) => leaf,
        };

        // Upgrade root leaf from small to big blobs
        let mut buf = BigBlobsBuf::uninit();
        let new = BigBlobs::construct_at(buf.as_mut_ptr().cast(), (*this.cast::<Repr>()).alloc, true);
        new.create(); // Throws
        for i in 0..old.size() {
            big::add(new.0 .0, old.get(i), NO_ZERO_TERM); // Throws
        }
        let (parent, ndx_in_parent) = (old.root.parent(), old.root.ndx_in_parent());
        old.destroy();

        let leaf = construct_leaf(this, true);
        let root = leaf.root();
        root.init_from_mem(new.0.get_mem());
        root.set_parent(parent, ndx_in_parent);
        root.update_parent(); // Throws
        (true, leaf)
    }
}

/// Room for an `ArrayBigBlobs` on the stack.
type BigBlobsBuf = MaybeUninit<[u64; L::ArrayBigBlobs_SIZE / 8]>;
const _: () = assert!(L::ArrayBigBlobs_SIZE.is_multiple_of(8));

/// `void ArrayBinary::add(BinaryData)`
///
/// # Safety
/// `this` must be attached. `value.data` must be null or readable for
/// `value.size` bytes.
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: BinaryData) {
    // SAFETY: same contract.
    unsafe {
        match upgraded_leaf(this, value.size).1 {
            Leaf::Small(leaf) => small::add(leaf.root.0, value, NO_ZERO_TERM),
            Leaf::Big(leaf) => big::add(leaf.0 .0, value, NO_ZERO_TERM),
        }
    }
}

/// `void ArrayBinary::set(size_t, BinaryData)`
///
/// # Safety
/// As for [`add`], and there must be more than `ndx` elements.
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: BinaryData) {
    // SAFETY: same contract.
    unsafe {
        match upgraded_leaf(this, value.size).1 {
            Leaf::Small(leaf) => small::set(leaf.root.0, ndx, value, NO_ZERO_TERM),
            Leaf::Big(leaf) => big::set(leaf.0 .0, ndx, value, NO_ZERO_TERM),
        }
    }
}

/// `void ArrayBinary::insert(size_t, BinaryData)`
///
/// # Safety
/// As for [`add`], and there must be at least `ndx` elements.
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: BinaryData) {
    // SAFETY: same contract.
    unsafe {
        match upgraded_leaf(this, value.size).1 {
            Leaf::Small(leaf) => small::insert(leaf.root.0, ndx, value, NO_ZERO_TERM),
            Leaf::Big(leaf) => big::insert(leaf.0 .0, ndx, value, NO_ZERO_TERM),
        }
    }
}

/// `BinaryData ArrayBinary::get(size_t) const`
///
/// # Safety
/// `this` must be attached with more than `ndx` elements.
pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> BinaryData {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(leaf) => leaf.get(ndx),
            Leaf::Big(leaf) => leaf.get(ndx),
        }
    }
}

/// `BinaryData ArrayBinary::get_at(size_t, size_t& pos) const`
///
/// # Safety
/// As for [`get`], and `pos` must be valid for reads and writes.
pub unsafe extern "C" fn get_at(this: *const u8, ndx: usize, pos: *mut usize) -> BinaryData {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(leaf) => {
                *pos = 0;
                leaf.get(ndx)
            }
            Leaf::Big(leaf) => big::get_at(leaf.0 .0, ndx, pos),
        }
    }
}

/// `Mixed ArrayBinary::get_any(size_t) const override` → `Mixed(get(ndx))`.
/// `Mixed` is returned through `sret`. As in C++, a null value sets only the
/// type, and the padding is never written.
///
/// # Safety
/// As for [`get`], and `ret` must be writable.
pub unsafe extern "C" fn get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe {
        let v = get(this, ndx);
        if v.is_null() {
            (*ret).m_type = 0;
        } else {
            (*ret).m_type = MIXED_TYPE_BINARY;
            (*ret).w = [v.data as u64, v.size as u64];
        }
    }
    ret
}

/// `bool ArrayBinary::is_null(size_t) const`
///
/// # Safety
/// As for [`get`].
pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(leaf) => leaf.is_null(ndx),
            Leaf::Big(leaf) => leaf.is_null(ndx),
        }
    }
}

/// `void ArrayBinary::erase(size_t)`
///
/// # Safety
/// As for [`get`]. Nothing may use the element after this call.
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(leaf) => small::erase(leaf.root.0, ndx),
            Leaf::Big(leaf) => leaf.erase(ndx),
        }
    }
}

/// `void ArrayBinary::move(ArrayBinary& dst, size_t ndx)`
///
/// # Safety
/// `this` and `dst` must be attached and different, and `this` must have at
/// least `ndx` elements.
pub unsafe extern "C-unwind" fn r#move(this: *mut u8, dst: *mut u8, ndx: usize) {
    // SAFETY: every index is below the size, and the elements are copied before
    // they are removed.
    unsafe {
        for i in ndx..size(this) {
            add(dst, get(this, i));
        }
        match Leaf::of(this) {
            Leaf::Small(leaf) => leaf.truncate(ndx),
            Leaf::Big(leaf) => leaf.0.truncate_and_destroy_children(ndx),
        }
    }
}

/// `void ArrayBinary::clear()`
///
/// # Safety
/// `this` must be attached. Nothing may use its elements after this call.
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(leaf) => leaf.clear(),
            Leaf::Big(leaf) => leaf.0.truncate_and_destroy_children(0),
        }
    }
}

/// `size_t ArrayBinary::find_first(BinaryData, size_t begin, size_t end) const noexcept`
///
/// # Safety
/// `this` must be attached. `end` must be `usize::MAX` or at most its size.
/// `value.data` must be null or readable for `value.size` bytes.
pub unsafe extern "C" fn find_first(this: *const u8, value: BinaryData, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(leaf) => small::find_first(leaf.root.0, value, NO_ZERO_TERM, begin, end),
            Leaf::Big(leaf) => big::find_first(leaf.0 .0, value, NO_ZERO_TERM, begin, end),
        }
    }
}
