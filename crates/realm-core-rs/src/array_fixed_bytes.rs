//! Port of `upstream/src/realm/array_fixed_bytes.cpp`.
//!
//! `ArrayFixedBytes<T, N>` is the leaf for ObjectId (N = 12) and UUID (N = 16)
//! columns, and `ArrayFixedBytesNull<T, N>` is its nullable variant. The
//! on-disk layout is a byte array (`wtype_Multiply`, width 1) cut into blocks
//! of `8N + 1` bytes. Each block starts with a null bitmap byte for its 8
//! elements, followed by the 8 values. A null element also stores a
//! recognisable sentinel value (`DEADDEAD…` / `DEADBEEF-…`). That sentinel is
//! in the file, so it is part of what the byte compare checks.
//!
//! The .cpp explicitly instantiates both classes for both types. Its object
//! was the only definer of every member, including the header-inline ones it
//! emitted out of line (`size`, `get`, `Pos::*`, `get_pos`, …), the two
//! vtables, typeinfos and names, and the thunks. All of them are defined
//! here, once per instantiation, by `fixed_bytes!`.
//!
//! ## Object layout (measured, see abi/layout.rs)
//!
//! `class ArrayFixedBytes : public ArrayPayload, protected Array` — 120 bytes,
//! the same shape as `ArrayDecimal128`: payload vptr at 0, `Array` at 8, the
//! `ArrayParent` vptr at 64. `ArrayFixedBytesNull` adds no fields.
//!
//! ## Return conventions (read from the oracle's object)
//!
//! * `ObjectId` (12 bytes) and `UUID` (16 bytes) are trivially copyable and
//!   come back in rax:rdx.
//! * `std::optional<ObjectId>` (13 bytes) also comes back in rax:rdx, with the
//!   engaged flag in byte 12. `std::optional<UUID>` (17 bytes) is returned
//!   through a hidden sret pointer.
//! * `Mixed` (24 bytes) is returned through sret. Only `m_type`, and the value
//!   when non-null, are written.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::{ops::Range, slice};

use crate::abi::array::{ArrayPtr};
use crate::abi::layout as L;
use crate::fixed_blocks as blocks;
use crate::types::Mixed;

const ARRAY_BASE: usize = 8;
const PARENT_BASE: usize = ARRAY_BASE + L::Array_ARRAYPARENT_BASE;
const _: () = assert!(PARENT_BASE == 64);
const _: () = assert!(L::ArrayObjectId_SIZE == 120 && L::ArrayObjectIdNull_SIZE == 120);
const _: () = assert!(L::ArrayUUID_SIZE == 120 && L::ArrayUUIDNull_SIZE == 120);

/// `realm::npos`
const NPOS: usize = usize::MAX;

/// Two integer registers (rax, rdx).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct R2 {
    pub lo: u64,
    pub hi: u64,
}

impl R2 {
    /// The first `N` bytes, which are the value of a type of that size.
    pub(crate) fn bytes<const N: usize>(self) -> [u8; N] {
        let bytes = (u128::from(self.lo) | u128::from(self.hi) << 64).to_le_bytes();
        *bytes.first_chunk().expect("the value has at most 16 bytes")
    }
}

/// `std::optional<T>`, for a `T` of `N` bytes. C++ leaves the value of an empty one
/// uninitialized, so read it only through [`Opt::read`].
#[repr(C)]
pub struct Opt<const N: usize> {
    value: [u8; N],
    engaged: u8,
}
const _: () = assert!(size_of::<Opt<12>>() == L::OPTIONAL_OBJECTID_SIZE);
const _: () = assert!(size_of::<Opt<16>>() == L::OPTIONAL_UUID_SIZE);

impl<const N: usize> From<Option<[u8; N]>> for Opt<N> {
    fn from(value: Option<[u8; N]>) -> Self {
        Opt { value: value.unwrap_or([0; N]), engaged: u8::from(value.is_some()) }
    }
}

impl<const N: usize> Opt<N> {
    /// # Safety
    /// `this` must point to a C++ `std::optional`.
    pub(crate) unsafe fn read(this: *const Self) -> Option<[u8; N]> {
        // SAFETY: the flag is always set, and the value is if the flag says so.
        unsafe { ((*this).engaged != 0).then(|| (*this).value) }
    }

    /// Store `value`. As in C++, null sets only the flag.
    ///
    /// # Safety
    /// `this` must be writable.
    unsafe fn write(this: *mut Self, value: Option<[u8; N]>) {
        // SAFETY: same contract.
        unsafe {
            (*this).engaged = u8::from(value.is_some());
            if let Some(value) = value {
                (*this).value = value;
            }
        }
    }
}

/// Up to 16 value bytes packed into two little-endian words.
#[inline]
fn pack(value: &[u8]) -> R2 {
    let mut bytes = [0; 16];
    bytes[..value.len()].copy_from_slice(value);
    let words = u128::from_le_bytes(bytes);
    R2 { lo: words as u64, hi: (words >> 64) as u64 }
}

/// The array of a C++ `ArrayFixedBytes` or `ArrayFixedBytesNull` with values of `N`
/// bytes. It is **attached** or **writable** when its array is.
#[derive(Clone, Copy)]
struct Leaf<const N: usize>(ArrayPtr);

impl<const N: usize> Leaf<N> {
    fn new(this: *const u8) -> Self {
        Leaf(ArrayPtr(this.cast_mut().wrapping_add(ARRAY_BASE)))
    }

    /// The number of elements.
    ///
    /// # Safety
    /// Needs an attached leaf.
    unsafe fn size(self) -> usize {
        // SAFETY: same contract. The array's own size is in bytes.
        blocks::element_count(N, unsafe { self.0.size() })
    }

    /// The blocks.
    ///
    /// # Safety
    /// Needs an attached leaf, which must not change while the slice is in use.
    unsafe fn payload<'a>(self) -> &'a [u8] {
        // SAFETY: the array's size is the length of its payload in bytes.
        unsafe { slice::from_raw_parts(self.0.data(), self.0.size()) }
    }

    /// The range that `begin` and `end` name, where `NPOS` stands for the size.
    ///
    /// # Safety
    /// Needs an attached leaf.
    unsafe fn range(self, begin: usize, end: usize) -> Range<usize> {
        // SAFETY: same contract.
        begin..if end == NPOS { unsafe { self.size() } } else { end }
    }
}

/// Store `value` as a `Mixed` of type `m_type`. As in C++, null sets only the type,
/// and the bytes that a value does not use are never written.
///
/// # Safety
/// `ret` must be writable.
unsafe fn write_mixed<const N: usize>(ret: *mut Mixed, m_type: u32, value: Option<[u8; N]>) {
    const { assert!(N <= 16 && L::Mixed_id_val == 8 && L::Mixed_uuid_val == 8) };
    // SAFETY: the value fits in the two words after the type.
    unsafe {
        (*ret).m_type = if value.is_some() { m_type } else { 0 };
        if let Some(value) = value {
            (&raw mut (*ret).w).cast::<[u8; N]>().write(value);
        }
    }
}

macro_rules! fixed_bytes {
    (
        mod $m:ident;
        N = $n:expr;
        tag = $tag:literal;
        sentinel = $sentinel:expr;
        mixed_type = $mixed_type:expr;
        $($extra:item)*
    ) => {
        pub mod $m {
            use super::*;

            pub const N: usize = $n;
            pub const SENTINEL: [u8; N] = $sentinel;

            fn leaf(this: *const u8) -> Leaf<N> {
                Leaf::new(this)
            }

            // ---------------------------------------------------------------
            // ArrayFixedBytes
            //
            // In the contracts below, a leaf is one of the two C++ classes for
            // this type of value, and a change needs a valid or null parent.
            // ---------------------------------------------------------------

            /// # Safety
            /// `this` must be an attached leaf.
            pub unsafe extern "C" fn size(this: *const u8) -> usize {
                // SAFETY: same contract.
                unsafe { leaf(this).size() }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
                // SAFETY: nothing changes the leaf during the call.
                unsafe { leaf(this).0.width() == 0 || blocks::is_null::<N>(leaf(this).payload(), ndx) }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> R2 {
                // SAFETY: nothing changes the leaf during the call.
                unsafe { pack(&blocks::value::<N>(leaf(this).payload(), ndx)) }
            }

            /// `Mixed get_any(size_t) const override` → `Mixed(get(ndx))`. No null
            /// check in the base class.
            ///
            /// # Safety
            /// As for [`get`], and `ret` must be writable.
            pub unsafe extern "C" fn get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
                // SAFETY: nothing changes the leaf during the call.
                unsafe {
                    let value = blocks::value::<N>(leaf(this).payload(), ndx);
                    write_mixed(ret, $mixed_type, Some(value));
                    ret
                }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            /// `value` must point to a value that is not in the leaf.
            pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: *const [u8; N]) {
                // SAFETY: `copy_on_write` makes the leaf writable.
                unsafe {
                    leaf(this).0.copy_on_write(); // Throws
                    let payload = leaf(this).0.payload_mut();
                    blocks::set_value(payload, ndx, &*value);
                    blocks::set_null_bit::<N>(payload, ndx, false);
                }
            }

            /// # Safety
            /// `this` must be an attached leaf with at least `ndx` elements.
            /// `value` must point to a value that is not in the leaf.
            pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: *const [u8; N]) {
                // SAFETY: `alloc` makes the leaf writable, with room for one more element.
                unsafe {
                    let old_size = leaf(this).size();
                    // Allocate room for the new value
                    leaf(this).0.alloc(blocks::payload_len(N, old_size + 1), 1); // Throws
                    blocks::insert(leaf(this).0.payload_mut(), old_size, ndx, &*value);
                }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
                // SAFETY: `copy_on_write` makes the leaf writable.
                unsafe {
                    let a = leaf(this).0;
                    a.copy_on_write(); // Throws
                    let old_size = leaf(this).size();
                    let new_len = blocks::payload_len(N, old_size - 1);
                    a.set_size_field(new_len);
                    a.set_header_size(new_len);
                    blocks::erase::<N>(a.payload_mut(), old_size, ndx);
                }
            }

            /// # Safety
            /// `this` and `dst_arr` must be attached and different leaves, and `this` must
            /// have at least `ndx` elements.
            pub unsafe extern "C-unwind" fn move_(this: *mut u8, dst_arr: *mut u8, ndx: usize) {
                // SAFETY: `alloc` makes `dst` writable, with room for the elements. The two
                // leaves have different nodes.
                unsafe {
                    let (src, dst) = (leaf(this), leaf(dst_arr));
                    let (src_size, dst_size) = (src.size(), dst.size());
                    dst.0.alloc(blocks::payload_len(N, dst_size + src_size - ndx), 1); // Throws
                    blocks::append::<N>(dst.0.payload_mut(), dst_size, src.payload(), ndx..src_size);
                    truncate(this, ndx); // Throws
                }
            }

            /// # Safety
            /// `this` must be an attached leaf with at least `ndx` elements.
            pub unsafe extern "C-unwind" fn truncate(this: *mut u8, ndx: usize) {
                // SAFETY: same contract.
                unsafe { leaf(this).0.truncate(blocks::payload_len(N, ndx)) }
            }

            /// # Safety
            /// `this` must be an attached leaf, and `value` must point to a value.
            /// `end` must be `NPOS` or at most the size.
            pub unsafe extern "C" fn find_first(
                this: *const u8,
                value: *const [u8; N],
                start: usize,
                end: usize,
            ) -> usize {
                // SAFETY: nothing changes the leaf during the call.
                unsafe {
                    let payload = leaf(this).payload();
                    let value = Some(*value);
                    let found = leaf(this).range(start, end).find(|&i| blocks::get(payload, i) == value);
                    found.unwrap_or(NPOS)
                }
            }

            // ---------------------------------------------------------------
            // ArrayFixedBytesNull
            //
            // `const std::optional<T>&` is a pointer to {T value; bool engaged}.
            // ---------------------------------------------------------------

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            /// `value` must point to a `std::optional` that is not in the leaf.
            pub unsafe extern "C-unwind" fn null_set(this: *mut u8, ndx: usize, value: *const Opt<N>) {
                // SAFETY: same contract.
                unsafe {
                    match Opt::read(value) {
                        Some(value) => set(this, ndx, &value),
                        None => null_set_null(this, ndx),
                    }
                }
            }

            /// # Safety
            /// `this` must be an attached leaf with at least `ndx` elements.
            /// `value` must point to a `std::optional` that is not in the leaf.
            pub unsafe extern "C-unwind" fn null_insert(this: *mut u8, ndx: usize, value: *const Opt<N>) {
                // SAFETY: same contract.
                unsafe {
                    let value = Opt::read(value);
                    insert(this, ndx, &value.unwrap_or(SENTINEL)); // Throws
                    if value.is_none() {
                        null_set_null(this, ndx);
                    }
                }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            pub unsafe extern "C-unwind" fn null_set_null(this: *mut u8, ndx: usize) {
                // SAFETY: `copy_on_write` makes the leaf writable.
                unsafe {
                    leaf(this).0.copy_on_write(); // Throws
                    let payload = leaf(this).0.payload_mut();
                    blocks::set_value(payload, ndx, &SENTINEL);
                    blocks::set_null_bit::<N>(payload, ndx, true);
                }
            }

            /// # Safety
            /// As for [`get`], and `ret` must be writable.
            pub unsafe extern "C" fn null_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
                // SAFETY: nothing changes the leaf during the call.
                unsafe {
                    write_mixed(ret, $mixed_type, blocks::get::<N>(leaf(this).payload(), ndx));
                    ret
                }
            }

            /// # Safety
            /// `this` must be an attached leaf, and `value` must point to a `std::optional`.
            /// `end` must be `NPOS` or at most the size.
            pub unsafe extern "C" fn null_find_first(
                this: *const u8,
                value: *const Opt<N>,
                begin: usize,
                end: usize,
            ) -> usize {
                // SAFETY: same contract.
                unsafe {
                    match Opt::read(value) {
                        Some(value) => find_first(this, &value, begin, end),
                        None => null_find_first_null(this, begin, end),
                    }
                }
            }

            /// # Safety
            /// `this` must be an attached leaf. `end` must be `NPOS` or at most the size.
            pub unsafe extern "C" fn null_find_first_null(this: *const u8, start: usize, end: usize) -> usize {
                // SAFETY: nothing changes the leaf during the call.
                unsafe { blocks::find_null::<N>(leaf(this).payload(), leaf(this).range(start, end)).unwrap_or(NPOS) }
            }

            $($extra)*
        }
    };
}

fixed_bytes! {
    mod object_id;
    N = 12;
    tag = "INS_8ObjectIdELi12EE";
    sentinel = L::ObjectId_NULL_SENTINEL;
    mixed_type = L::Mixed_TYPE_OBJECTID;

    /// `std::optional<ObjectId> get(size_t) const noexcept` — 13 bytes in
    /// rax:rdx; engaged flag is byte 12 (bit 32 of rdx). A disengaged result's
    /// value bytes are indeterminate in C++; zero here.
    ///
    /// # Safety
    /// As for [`get`].
    pub unsafe extern "C" fn null_get(this: *const u8, ndx: usize) -> R2 {
        // SAFETY: nothing changes the leaf during the call.
        let Some(value) = (unsafe { blocks::get::<N>(leaf(this).payload(), ndx) }) else {
            return R2 { lo: 0, hi: 0 };
        };
        let r = pack(&value);
        R2 { lo: r.lo, hi: r.hi | (1u64 << 32) }
    }

}

fixed_bytes! {
    mod uuid;
    N = 16;
    tag = "INS_4UUIDELi16EE";
    sentinel = L::UUID_NULL_SENTINEL;
    mixed_type = L::Mixed_TYPE_UUID;

    /// `std::optional<UUID> get(size_t) const noexcept` — 17 bytes, returned
    /// through sret. A disengaged result writes only the flag (byte 16).
    ///
    /// # Safety
    /// As for [`get`], and `ret` must be writable.
    pub unsafe extern "C" fn null_get(ret: *mut Opt<N>, this: *const u8, ndx: usize) -> *mut Opt<N> {
        // SAFETY: nothing changes the leaf during the call.
        unsafe { Opt::write(ret, blocks::get(leaf(this).payload(), ndx)) };
        ret
    }

}

const _: () = assert!(L::OPTIONAL_OBJECTID_SIZE == 13 && L::OPTIONAL_UUID_SIZE == 17);
const _: () = assert!(L::ObjectId_SIZE == 12 && L::UUID_SIZE == 16);
