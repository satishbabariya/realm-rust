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

use crate::abi::array::{vtable_fn, ArrayPtr};
use crate::abi::layout as L;
use crate::fixed_blocks as blocks;
use crate::node::array_payload_d2;
use crate::types::Mixed;

const ARRAY_BASE: usize = 8;
const PARENT_BASE: usize = ARRAY_BASE + L::Array_ARRAYPARENT_BASE;
const _: () = assert!(PARENT_BASE == 64);
const _: () = assert!(L::ArrayObjectId_SIZE == 120 && L::ArrayObjectIdNull_SIZE == 120);
const _: () = assert!(L::ArrayUUID_SIZE == 120 && L::ArrayUUIDNull_SIZE == 120);
const OBJECT_SIZE: usize = 120;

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

/// `ArrayFixedBytes<...>::Pos` — `{size_t base_byte; size_t offset;}`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Pos {
    pub base_byte: usize,
    pub offset: usize,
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

pub use crate::abi::vtable::Slot;

const fn word(v: i64) -> Slot {
    Slot(v as usize as *const u8)
}

/// Copies a `&str` into a NUL-terminated byte array (typeinfo names).
const fn cstr<const M: usize>(s: &str) -> [u8; M] {
    let b = s.as_bytes();
    assert!(b.len() + 1 == M);
    let mut a = [0u8; M];
    let mut i = 0;
    while i < b.len() {
        a[i] = b[i];
        i += 1;
    }
    a
}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, size: usize);

    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm12ArrayPayloadE"]
    static TYPEINFO_ARRAY_PAYLOAD: u8;
    #[link_name = "_ZTIN5realm5ArrayE"]
    static TYPEINFO_ARRAY: u8;

    // Inherited virtuals that other objects define; only their addresses go in
    // the vtables, so they are declared with no signature.
    #[link_name = "_ZNK5realm12ArrayPayload9need_specEv"]
    fn need_spec_();
    #[link_name = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm"]
    fn set_spec_();
    #[link_name = "_ZNK5realm4Node15calc_item_countEmm"]
    fn node_calc_item_count_();
    #[link_name = "_ZN5realm5Array16update_child_refEmm"]
    fn array_update_child_ref_();
    #[link_name = "_ZNK5realm5Array13get_child_refEm"]
    fn array_get_child_ref_();
    #[link_name = "_ZThn56_NK5realm5Array13get_child_refEm"]
    fn thunk56_get_child_ref_();
    #[link_name = "_ZThn56_N5realm5Array16update_child_refEmm"]
    fn thunk56_update_child_ref_();
}

const fn fp(f: unsafe extern "C" fn()) -> Slot {
    Slot(f as *const u8)
}

/// Byte offset of `calc_byte_len` from the primary vtable address point
/// (slot 7: D1, D0, init_from_ref, set_parent, get_any, need_spec, set_spec,
/// calc_byte_len).
const CALC_BYTE_LEN_VOFF: usize = 7 * 8;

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

            /// The index of the element at `p`.
            fn index(p: Pos) -> usize {
                p.base_byte / blocks::block_len(N) * 8 + p.offset
            }

            // ---------------------------------------------------------------
            // ArrayFixedBytes
            //
            // In the contracts below, a leaf is one of the two C++ classes for
            // this type of value, and a change needs a valid or null parent.
            // ---------------------------------------------------------------

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "7get_posEm")]
            pub extern "C" fn get_pos(ndx: usize) -> Pos {
                Pos { base_byte: (ndx / 8).wrapping_mul(blocks::block_len(N)), offset: ndx % 8 }
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "19calc_required_bytesEm")]
            pub extern "C" fn calc_required_bytes(n: usize) -> usize {
                blocks::payload_len(N, n)
            }

            /// # Safety
            /// `p` must be the position of an element in the leaf `this`, which must be writable.
            /// `v` must point to a value.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos9set_valueEPS2_RKS1_")]
            pub unsafe extern "C" fn pos_set_value(p: *const Pos, this: *mut u8, v: *const [u8; N]) {
                // SAFETY: same contract.
                unsafe {
                    let value = *v;
                    blocks::set_value(leaf(this).0.payload_mut(), index(*p), &value);
                }
            }

            /// # Safety
            /// `p` must be the position of an element in the leaf `this`, which must be attached.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos9get_valueEPKS2_")]
            pub unsafe extern "C" fn pos_get_value(p: *const Pos, this: *const u8) -> *const [u8; N] {
                // SAFETY: the value is this far into the payload.
                unsafe {
                    let Pos { base_byte, offset } = *p;
                    leaf(this).0.data().add(base_byte + 1 + offset * N).cast()
                }
            }

            /// # Safety
            /// `p` must be the position of an element in the leaf `this`, which must be writable.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos8set_nullEPS2_b")]
            pub unsafe extern "C" fn pos_set_null(p: *const Pos, this: *mut u8, new_is_null: u32) {
                // GCC leaves the upper bits of narrow argument registers undefined.
                let new_is_null: bool = new_is_null as u8 != 0;
                // SAFETY: same contract.
                unsafe { blocks::set_null_bit::<N>(leaf(this).0.payload_mut(), index(*p), new_is_null) }
            }

            /// # Safety
            /// `p` must be the position of an element in the leaf `this`, which must be attached.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos7is_nullEPKS2_")]
            pub unsafe extern "C" fn pos_is_null(p: *const Pos, this: *const u8) -> bool {
                // SAFETY: nothing changes the leaf during the call.
                unsafe { blocks::is_null::<N>(leaf(this).payload(), index(*p)) }
            }

            /// `static ObjectType default_value(bool)` → `ObjectType()`, all zero.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "13default_valueEb")]
            pub extern "C" fn default_value(_nullable: u32) -> R2 {
                R2 { lo: 0, hi: 0 }
            }

            /// # Safety
            /// `this` must be a constructed leaf.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "6createEv")]
            pub unsafe extern "C-unwind" fn create(this: *mut u8) {
                // SAFETY: a constructed leaf holds a valid allocator, and `create_static`
                // returns a new node in it.
                unsafe {
                    let a = leaf(this).0;
                    let mem = crate::abi::array::create_static(
                        0, // type_Normal
                        false,
                        L::NodeHeader_wtype_Multiply,
                        0,
                        0,
                        a.alloc_ptr(),
                    ); // Throws
                    a.init_from_mem(mem);
                }
            }

            /// # Safety
            /// `this` must be a constructed leaf, and `ref` one of its kind in its allocator.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "13init_from_refEm")]
            pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
                // SAFETY: same contract.
                unsafe { leaf(this).0.init_from_ref(r#ref) };
            }

            /// # Safety
            /// `this` must be a constructed leaf. `parent` must be null, or an `ArrayParent`
            /// that outlives it.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "10set_parentEPNS_11ArrayParentEm")]
            pub unsafe extern "C" fn set_parent(this: *mut u8, parent: *mut u8, ndx_in_parent: usize) {
                // SAFETY: same contract.
                unsafe { leaf(this).0.set_parent(parent, ndx_in_parent) };
            }

            /// # Safety
            /// `this` must be an attached leaf.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "4sizeEv")]
            pub unsafe extern "C" fn size(this: *const u8) -> usize {
                // SAFETY: same contract.
                unsafe { leaf(this).size() }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "7is_nullEm")]
            pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
                // SAFETY: nothing changes the leaf during the call.
                unsafe { leaf(this).0.width() == 0 || blocks::is_null::<N>(leaf(this).payload(), ndx) }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3getEm")]
            pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> R2 {
                // SAFETY: nothing changes the leaf during the call.
                unsafe { pack(&blocks::value::<N>(leaf(this).payload(), ndx)) }
            }

            /// `Mixed get_any(size_t) const override` → `Mixed(get(ndx))`. No null
            /// check in the base class.
            ///
            /// # Safety
            /// As for [`get`], and `ret` must be writable.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "7get_anyEm")]
            pub unsafe extern "C" fn get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
                // SAFETY: nothing changes the leaf during the call.
                unsafe {
                    let value = blocks::value::<N>(leaf(this).payload(), ndx);
                    write_mixed(ret, $mixed_type, Some(value));
                    ret
                }
            }

            /// # Safety
            /// `this` must be an attached leaf. `value` must point to a value that is not in the leaf.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "3addERKS1_")]
            pub unsafe extern "C-unwind" fn add(this: *mut u8, value: *const [u8; N]) {
                // SAFETY: same contract.
                unsafe { insert(this, leaf(this).size(), value) };
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            /// `value` must point to a value that is not in the leaf.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "3setEmRKS1_")]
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
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "6insertEmRKS1_")]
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
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "5eraseEm")]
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
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "4moveERS2_m")]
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
            /// `this` must be an attached leaf.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "5clearEv")]
            pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
                // SAFETY: same contract.
                unsafe { truncate(this, 0) }
            }

            /// # Safety
            /// `this` must be an attached leaf with at least `ndx` elements.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "8truncateEm")]
            pub unsafe extern "C-unwind" fn truncate(this: *mut u8, ndx: usize) {
                // SAFETY: same contract.
                unsafe { leaf(this).0.truncate(blocks::payload_len(N, ndx)) }
            }

            /// # Safety
            /// `this` must be an attached leaf, and `value` must point to a value.
            /// `end` must be `NPOS` or at most the size.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "10find_firstERKS1_mm")]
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

            /// `size_t calc_byte_len(size_t num_items, size_t) const override`
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "13calc_byte_lenEmm")]
            pub extern "C" fn calc_byte_len(_this: *const u8, num_items: usize, _width: usize) -> usize {
                num_items + crate::abi::array::HEADER_SIZE
            }

            #[export_name = concat!("_ZThn8_NK5realm15ArrayFixedBytes", $tag, "13calc_byte_lenEmm")]
            pub extern "C" fn thunk8_calc_byte_len(this: *const u8, num_items: usize, width: usize) -> usize {
                calc_byte_len(this.wrapping_sub(ARRAY_BASE), num_items, width)
            }

            /// `bool is_valid_ndx(size_t) const` — a virtual call to
            /// `calc_byte_len` (GCC guards a devirtualised copy; same result).
            ///
            /// # Safety
            /// `this` must be an attached leaf.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "12is_valid_ndxEm")]
            pub unsafe extern "C" fn is_valid_ndx(this: *const u8, ndx: usize) -> bool {
                // SAFETY: the slot holds a function of this type.
                unsafe {
                    let f: unsafe extern "C" fn(*const u8, usize, usize) -> usize = vtable_fn(this, CALC_BYTE_LEN_VOFF);
                    f(this, ndx, 0) <= leaf(this).0.size()
                }
            }

            // ---------------------------------------------------------------
            // ArrayFixedBytesNull
            //
            // `const std::optional<T>&` is a pointer to {T value; bool engaged}.
            // ---------------------------------------------------------------

            /// # Safety
            /// `this` must be writable for `OBJECT_SIZE` bytes. `alloc` must be a valid
            /// allocator that outlives it.
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "C2ERNS_9AllocatorE")]
            pub unsafe extern "C" fn null_ctor_base(this: *mut u8, alloc: *const u8) {
                // SAFETY: all of these are inside the object and the vtable.
                unsafe {
                    // Fields the C++ leaves indeterminate (m_ref, bounds) are zero here.
                    this.write_bytes(0, OBJECT_SIZE);
                    let vt = NULL_VTABLE.as_ptr().cast::<u8>();
                    this.cast::<*const u8>().write(vt.add(0x10));
                    this.add(ARRAY_BASE).cast::<*const u8>().write(vt.add(0x60));
                    this.add(PARENT_BASE).cast::<*const u8>().write(vt.add(0xa0));
                    this.add(ARRAY_BASE + L::Array_m_alloc).cast::<*const u8>().write(alloc);
                }
            }

            /// # Safety
            /// As for [`null_ctor_base`].
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "C1ERNS_9AllocatorE")]
            pub unsafe extern "C" fn null_ctor_complete(this: *mut u8, alloc: *const u8) {
                // SAFETY: same contract.
                unsafe { null_ctor_base(this, alloc) }
            }

            /// # Safety
            /// `this` must be an attached leaf with more than `ndx` elements.
            /// `value` must point to a `std::optional` that is not in the leaf.
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "3setEmRKSt8optionalIS1_E")]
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
            /// `this` must be an attached leaf.
            /// `value` must point to a `std::optional` that is not in the leaf.
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "3addERKSt8optionalIS1_E")]
            pub unsafe extern "C-unwind" fn null_add(this: *mut u8, value: *const Opt<N>) {
                // SAFETY: same contract.
                unsafe { null_insert(this, leaf(this).size(), value) }
            }

            /// # Safety
            /// `this` must be an attached leaf with at least `ndx` elements.
            /// `value` must point to a `std::optional` that is not in the leaf.
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "6insertEmRKSt8optionalIS1_E")]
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
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "8set_nullEm")]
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
            #[export_name = concat!("_ZNK5realm19ArrayFixedBytesNull", $tag, "7get_anyEm")]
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
            #[export_name = concat!("_ZNK5realm19ArrayFixedBytesNull", $tag, "10find_firstERKSt8optionalIS1_Emm")]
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
            #[export_name = concat!("_ZNK5realm19ArrayFixedBytesNull", $tag, "15find_first_nullEmm")]
            pub unsafe extern "C" fn null_find_first_null(this: *const u8, start: usize, end: usize) -> usize {
                // SAFETY: nothing changes the leaf during the call.
                unsafe { blocks::find_null::<N>(leaf(this).payload(), leaf(this).range(start, end)).unwrap_or(NPOS) }
            }

            // ---------------------------------------------------------------
            // Destructors and thunks. Both classes' destructors store the BASE
            // class's primary vptr and tail-call ~ArrayPayload (what GCC emitted).
            // ---------------------------------------------------------------

            /// # Safety
            /// `this` must be a constructed leaf that is not used again.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "D2Ev")]
            pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
                // SAFETY: the object starts with its vptr.
                unsafe {
                    this.cast::<*const u8>().write(VTABLE.as_ptr().cast::<u8>().wrapping_add(16));
                    array_payload_d2(this);
                }
            }
            /// # Safety
            /// As for [`dtor_d2`].
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "D1Ev")]
            pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
                // SAFETY: same contract.
                unsafe { dtor_d2(this) }
            }
            /// # Safety
            /// As for [`dtor_d2`], and `this` must come from `operator new`.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "D0Ev")]
            pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
                // SAFETY: same contract.
                unsafe {
                    dtor_d1(this);
                    operator_delete_sized(this, OBJECT_SIZE);
                }
            }
            /// # Safety
            /// As for [`dtor_d2`].
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "D2Ev")]
            pub unsafe extern "C" fn null_dtor_d2(this: *mut u8) {
                // SAFETY: same contract.
                unsafe { dtor_d2(this) }
            }
            /// # Safety
            /// As for [`dtor_d2`].
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "D1Ev")]
            pub unsafe extern "C" fn null_dtor_d1(this: *mut u8) {
                // SAFETY: same contract.
                unsafe { dtor_d2(this) }
            }
            /// # Safety
            /// As for [`dtor_d0`].
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "D0Ev")]
            pub unsafe extern "C" fn null_dtor_d0(this: *mut u8) {
                // SAFETY: same contract.
                unsafe {
                    dtor_d2(this);
                    operator_delete_sized(this, OBJECT_SIZE);
                }
            }

            /// # Safety
            /// As for [`dtor_d1`], with `this` at the `Array` subobject.
            #[export_name = concat!("_ZThn8_N5realm15ArrayFixedBytes", $tag, "D1Ev")]
            pub unsafe extern "C" fn thunk8_d1(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { dtor_d1(this.sub(ARRAY_BASE)) }
            }
            /// # Safety
            /// As for [`dtor_d0`], with `this` at the `Array` subobject.
            #[export_name = concat!("_ZThn8_N5realm15ArrayFixedBytes", $tag, "D0Ev")]
            pub unsafe extern "C" fn thunk8_d0(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { dtor_d0(this.sub(ARRAY_BASE)) }
            }
            /// # Safety
            /// As for [`dtor_d1`], with `this` at the `ArrayParent` subobject.
            #[export_name = concat!("_ZThn64_N5realm15ArrayFixedBytes", $tag, "D1Ev")]
            pub unsafe extern "C" fn thunk64_d1(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { dtor_d1(this.sub(PARENT_BASE)) }
            }
            /// # Safety
            /// As for [`dtor_d0`], with `this` at the `ArrayParent` subobject.
            #[export_name = concat!("_ZThn64_N5realm15ArrayFixedBytes", $tag, "D0Ev")]
            pub unsafe extern "C" fn thunk64_d0(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { dtor_d0(this.sub(PARENT_BASE)) }
            }
            /// # Safety
            /// As for [`null_dtor_d1`], with `this` at the `Array` subobject.
            #[export_name = concat!("_ZThn8_N5realm19ArrayFixedBytesNull", $tag, "D1Ev")]
            pub unsafe extern "C" fn null_thunk8_d1(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { null_dtor_d1(this.sub(ARRAY_BASE)) }
            }
            /// # Safety
            /// As for [`null_dtor_d0`], with `this` at the `Array` subobject.
            #[export_name = concat!("_ZThn8_N5realm19ArrayFixedBytesNull", $tag, "D0Ev")]
            pub unsafe extern "C" fn null_thunk8_d0(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { null_dtor_d0(this.sub(ARRAY_BASE)) }
            }
            /// # Safety
            /// As for [`null_dtor_d1`], with `this` at the `ArrayParent` subobject.
            #[export_name = concat!("_ZThn64_N5realm19ArrayFixedBytesNull", $tag, "D1Ev")]
            pub unsafe extern "C" fn null_thunk64_d1(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { null_dtor_d1(this.sub(PARENT_BASE)) }
            }
            /// # Safety
            /// As for [`null_dtor_d0`], with `this` at the `ArrayParent` subobject.
            #[export_name = concat!("_ZThn64_N5realm19ArrayFixedBytesNull", $tag, "D0Ev")]
            pub unsafe extern "C" fn null_thunk64_d0(this: *mut u8) {
                // SAFETY: the subobject is this far into the object.
                unsafe { null_dtor_d0(this.sub(PARENT_BASE)) }
            }

            // ---------------------------------------------------------------
            // typeinfo names, typeinfo, vtables — slot for slot as GCC emitted
            // them (objdump -r of the oracle object's .data.rel.ro sections).
            // ---------------------------------------------------------------

            const NAME: &str = concat!("N5realm15ArrayFixedBytes", $tag, "E");
            const NULL_NAME: &str = concat!("N5realm19ArrayFixedBytesNull", $tag, "E");

            #[export_name = concat!("_ZTSN5realm15ArrayFixedBytes", $tag, "E")]
            pub static TYPEINFO_NAME: [u8; NAME.len() + 1] = cstr(NAME);
            #[export_name = concat!("_ZTSN5realm19ArrayFixedBytesNull", $tag, "E")]
            pub static NULL_TYPEINFO_NAME: [u8; NULL_NAME.len() + 1] = cstr(NULL_NAME);

            /// `__vmi_class_type_info`: ArrayPayload public at 0 (`0x2`), Array
            /// protected at 8 (`8 << 8`, no public bit).
            #[export_name = concat!("_ZTIN5realm15ArrayFixedBytes", $tag, "E")]
            pub static TYPEINFO: [Slot; 7] = [
                Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
                Slot(TYPEINFO_NAME.as_ptr()),
                word(2 << 32), // flags = 0, base_count = 2
                Slot(&raw const TYPEINFO_ARRAY_PAYLOAD),
                word(0x2),
                Slot(&raw const TYPEINFO_ARRAY),
                word((ARRAY_BASE as i64) << 8),
            ];

            /// `__si_class_type_info`: single public base at offset 0.
            #[export_name = concat!("_ZTIN5realm19ArrayFixedBytesNull", $tag, "E")]
            pub static NULL_TYPEINFO: [Slot; 3] = [
                Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
                Slot(NULL_TYPEINFO_NAME.as_ptr()),
                Slot(TYPEINFO.as_ptr().cast()),
            ];

            #[export_name = concat!("_ZTVN5realm15ArrayFixedBytes", $tag, "E")]
            pub static VTABLE: [Slot; 24] = [
                word(0),
                Slot(TYPEINFO.as_ptr().cast()),
                Slot(dtor_d1 as *const u8),
                Slot(dtor_d0 as *const u8),
                Slot(init_from_ref as *const u8),
                Slot(set_parent as *const u8),
                Slot(get_any as *const u8),
                fp(need_spec_),
                fp(set_spec_),
                Slot(calc_byte_len as *const u8),
                word(-(ARRAY_BASE as i64)),
                Slot(TYPEINFO.as_ptr().cast()),
                Slot(thunk8_d1 as *const u8),
                Slot(thunk8_d0 as *const u8),
                Slot(thunk8_calc_byte_len as *const u8),
                fp(node_calc_item_count_),
                fp(array_update_child_ref_),
                fp(array_get_child_ref_),
                word(-(PARENT_BASE as i64)),
                Slot(TYPEINFO.as_ptr().cast()),
                Slot(thunk64_d1 as *const u8),
                Slot(thunk64_d0 as *const u8),
                fp(thunk56_get_child_ref_),
                fp(thunk56_update_child_ref_),
            ];

            #[export_name = concat!("_ZTVN5realm19ArrayFixedBytesNull", $tag, "E")]
            pub static NULL_VTABLE: [Slot; 24] = [
                word(0),
                Slot(NULL_TYPEINFO.as_ptr().cast()),
                Slot(null_dtor_d1 as *const u8),
                Slot(null_dtor_d0 as *const u8),
                Slot(init_from_ref as *const u8),
                Slot(set_parent as *const u8),
                Slot(null_get_any as *const u8),
                fp(need_spec_),
                fp(set_spec_),
                Slot(calc_byte_len as *const u8),
                word(-(ARRAY_BASE as i64)),
                Slot(NULL_TYPEINFO.as_ptr().cast()),
                Slot(null_thunk8_d1 as *const u8),
                Slot(null_thunk8_d0 as *const u8),
                Slot(thunk8_calc_byte_len as *const u8),
                fp(node_calc_item_count_),
                fp(array_update_child_ref_),
                fp(array_get_child_ref_),
                word(-(PARENT_BASE as i64)),
                Slot(NULL_TYPEINFO.as_ptr().cast()),
                Slot(null_thunk64_d1 as *const u8),
                Slot(null_thunk64_d0 as *const u8),
                fp(thunk56_get_child_ref_),
                fp(thunk56_update_child_ref_),
            ];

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
    #[export_name = "_ZNK5realm19ArrayFixedBytesNullINS_8ObjectIdELi12EE3getEm"]
    pub unsafe extern "C" fn null_get(this: *const u8, ndx: usize) -> R2 {
        // SAFETY: nothing changes the leaf during the call.
        let Some(value) = (unsafe { blocks::get::<N>(leaf(this).payload(), ndx) }) else {
            return R2 { lo: 0, hi: 0 };
        };
        let r = pack(&value);
        R2 { lo: r.lo, hi: r.hi | (1u64 << 32) }
    }

    /// `static constexpr std::optional<ObjectId> default_value(bool nullable)`
    #[export_name = "_ZN5realm19ArrayFixedBytesNullINS_8ObjectIdELi12EE13default_valueEb"]
    pub extern "C" fn null_default_value(nullable: u32) -> R2 {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let nullable: bool = nullable as u8 != 0;
        if nullable {
            R2 { lo: 0, hi: 0 }
        } else {
            R2 { lo: 0, hi: 1u64 << 32 }
        }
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
    #[export_name = "_ZNK5realm19ArrayFixedBytesNullINS_4UUIDELi16EE3getEm"]
    pub unsafe extern "C" fn null_get(ret: *mut Opt<N>, this: *const u8, ndx: usize) -> *mut Opt<N> {
        // SAFETY: nothing changes the leaf during the call.
        unsafe { Opt::write(ret, blocks::get(leaf(this).payload(), ndx)) };
        ret
    }

    /// `static constexpr std::optional<UUID> default_value(bool nullable)`
    ///
    /// # Safety
    /// `ret` must be writable.
    #[export_name = "_ZN5realm19ArrayFixedBytesNullINS_4UUIDELi16EE13default_valueEb"]
    pub unsafe extern "C" fn null_default_value(ret: *mut Opt<N>, nullable: u32) -> *mut Opt<N> {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let nullable: bool = nullable as u8 != 0;
        // SAFETY: same contract.
        unsafe { Opt::write(ret, (!nullable).then_some([0; N])) };
        ret
    }
}

const _: () = assert!(core::mem::size_of::<[Slot; 24]>() == 0xc0);
const _: () = assert!(object_id::TYPEINFO_NAME.len() == 0x2e && object_id::NULL_TYPEINFO_NAME.len() == 0x32);
const _: () = assert!(uuid::TYPEINFO_NAME.len() == 0x2a && uuid::NULL_TYPEINFO_NAME.len() == 0x2e);
const _: () = assert!(L::OPTIONAL_OBJECTID_SIZE == 13 && L::OPTIONAL_UUID_SIZE == 17);
const _: () = assert!(L::ObjectId_SIZE == 12 && L::UUID_SIZE == 16);
