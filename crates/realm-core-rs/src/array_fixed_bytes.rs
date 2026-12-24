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

use crate::abi::array::ArrayPtr;
use crate::abi::layout as L;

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
pub struct R2 {
    pub lo: u64,
    pub hi: u64,
}

/// `ArrayFixedBytes<...>::Pos` — `{size_t base_byte; size_t offset;}`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Pos {
    pub base_byte: usize,
    pub offset: usize,
}

#[inline]
unsafe fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().add(ARRAY_BASE))
}

/// Up to 16 value bytes packed into two little-endian words.
#[inline]
unsafe fn pack(p: *const u8, n: usize) -> R2 {
    let mut b = [0u8; 16];
    core::ptr::copy_nonoverlapping(p, b.as_mut_ptr(), n);
    R2 {
        lo: u64::from_le_bytes(b[0..8].try_into().unwrap()),
        hi: u64::from_le_bytes(b[8..16].try_into().unwrap()),
    }
}

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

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
    #[link_name = "_ZN5realm12ArrayPayloadD2Ev"]
    fn array_payload_d2(this: *mut u8);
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
        mixed_val = $mixed_val:expr;
        $($extra:item)*
    ) => {
        pub mod $m {
            use super::*;

            pub const N: usize = $n;
            /// `s_block_size`: one null byte plus 8 values.
            pub const BLOCK: usize = N * 8 + 1;
            pub const SENTINEL: [u8; N] = $sentinel;

            // ---------------------------------------------------------------
            // Static and Pos helpers
            // ---------------------------------------------------------------

            /// `static Pos get_pos(size_t ndx)`. Wrapping, as the C++ is: `move`
            /// calls it with `size_t(-1)` when the destination is empty.
            #[inline]
            pub fn pos(ndx: usize) -> Pos {
                Pos { base_byte: (ndx / 8).wrapping_mul(BLOCK), offset: ndx % 8 }
            }

            /// `static size_t calc_required_bytes(size_t)`
            #[inline]
            pub fn required_bytes(n: usize) -> usize {
                n.wrapping_mul(N).wrapping_add(n.wrapping_add(7) / 8)
            }

            #[inline]
            unsafe fn value_ptr(this: *const u8, p: Pos) -> *mut u8 {
                arr(this).data().add(p.base_byte + 1 + p.offset * N)
            }

            #[inline]
            unsafe fn set_value(this: *mut u8, p: Pos, v: *const u8) {
                // A struct assignment in C++; source and destination never
                // overlap (different slots), but memmove semantics are harmless.
                core::ptr::copy(v, value_ptr(this, p), N);
            }

            #[inline]
            unsafe fn set_null_bit(this: *mut u8, p: Pos, new_is_null: bool) {
                let b = arr(this).data().add(p.base_byte);
                if new_is_null {
                    *b = (*b as i32 | (1i32 << p.offset)) as u8;
                } else {
                    *b = (*b as i32 & !(1i32 << p.offset)) as u8;
                }
            }

            #[inline]
            unsafe fn null_bit(this: *const u8, p: Pos) -> bool {
                (*arr(this).data().add(p.base_byte) as i32) & (1i32 << p.offset) != 0
            }

            #[inline]
            unsafe fn size_(this: *const u8) -> usize {
                let m = arr(this).size();
                (m - (m + BLOCK - 1) / BLOCK) / N
            }

            #[inline]
            unsafe fn eq_value(a: *const u8, b: *const u8) -> bool {
                core::slice::from_raw_parts(a, N) == core::slice::from_raw_parts(b, N)
            }

            // ---------------------------------------------------------------
            // ArrayFixedBytes
            // ---------------------------------------------------------------

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "7get_posEm")]
            pub extern "C" fn get_pos(ndx: usize) -> Pos {
                pos(ndx)
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "19calc_required_bytesEm")]
            pub extern "C" fn calc_required_bytes(n: usize) -> usize {
                required_bytes(n)
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos9set_valueEPS2_RKS1_")]
            pub unsafe extern "C" fn pos_set_value(p: *const Pos, this: *mut u8, v: *const u8) {
                set_value(this, *p, v);
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos9get_valueEPKS2_")]
            pub unsafe extern "C" fn pos_get_value(p: *const Pos, this: *const u8) -> *const u8 {
                value_ptr(this, *p)
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos8set_nullEPS2_b")]
            pub unsafe extern "C" fn pos_set_null(p: *const Pos, this: *mut u8, new_is_null: u32) {
                // GCC leaves the upper bits of narrow argument registers undefined.
                let new_is_null: bool = new_is_null as u8 != 0;
                set_null_bit(this, *p, new_is_null);
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3Pos7is_nullEPKS2_")]
            pub unsafe extern "C" fn pos_is_null(p: *const Pos, this: *const u8) -> bool {
                null_bit(this, *p)
            }

            /// `static ObjectType default_value(bool)` → `ObjectType()`, all zero.
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "13default_valueEb")]
            pub extern "C" fn default_value(_nullable: u32) -> R2 {
                // GCC leaves the upper bits of narrow argument registers undefined.
                let _nullable: bool = _nullable as u8 != 0;
                R2 { lo: 0, hi: 0 }
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "6createEv")]
            pub unsafe extern "C-unwind" fn create(this: *mut u8) {
                let a = arr(this);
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

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "13init_from_refEm")]
            pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
                arr(this).init_from_ref(r#ref);
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "10set_parentEPNS_11ArrayParentEm")]
            pub unsafe extern "C" fn set_parent(this: *mut u8, parent: *mut u8, ndx_in_parent: usize) {
                arr(this).set_parent(parent, ndx_in_parent);
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "4sizeEv")]
            pub unsafe extern "C" fn size(this: *const u8) -> usize {
                size_(this)
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "7is_nullEm")]
            pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
                arr(this).width() == 0 || null_bit(this, pos(ndx))
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "3getEm")]
            pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> R2 {
                pack(value_ptr(this, pos(ndx)), N)
            }

            /// `Mixed get_any(size_t) const override` → `Mixed(get(ndx))`. No null
            /// check in the base class.
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "7get_anyEm")]
            pub unsafe extern "C" fn get_any(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
                ret.add(L::Mixed_m_type).cast::<u32>().write($mixed_type);
                core::ptr::copy_nonoverlapping(value_ptr(this, pos(ndx)), ret.add($mixed_val), N);
                ret
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "3addERKS1_")]
            pub unsafe extern "C-unwind" fn add(this: *mut u8, value: *const u8) {
                insert(this, size_(this), value);
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "3setEmRKS1_")]
            pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: *const u8) {
                arr(this).copy_on_write();
                let p = pos(ndx);
                set_value(this, p, value);
                set_null_bit(this, p, false);
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "6insertEmRKS1_")]
            pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: *const u8) {
                let old_size = size_(this);
                // Allocate room for the new value
                arr(this).alloc(required_bytes(old_size + 1), 1); // Throws

                let mut dest = pos(old_size);

                // Initialize null byte when a new section is taken into use
                if old_size % 8 == 0 {
                    *arr(this).data().add(dest.base_byte) = 0;
                }

                // Make gap for new value
                let mut i = old_size;
                while i > ndx {
                    let src = pos(i - 1);
                    set_value(this, dest, value_ptr(this, src));
                    set_null_bit(this, dest, null_bit(this, src));
                    dest = src;
                    i -= 1;
                }

                // Set new value
                // Read through the reference only now, as the C++ does.
                set_value(this, dest, value);
                set_null_bit(this, dest, false);
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "5eraseEm")]
            pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
                let a = arr(this);
                a.copy_on_write();

                let new_size = size_(this) - 1;
                a.set_size_field(required_bytes(new_size));
                a.set_header_size(a.size());

                let mut dest = pos(ndx);
                for i in ndx..new_size {
                    let src = pos(i + 1);
                    set_value(this, dest, value_ptr(this, src));
                    set_null_bit(this, dest, null_bit(this, src));
                    dest = src;
                }
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "4moveERS2_m")]
            pub unsafe extern "C-unwind" fn move_(this: *mut u8, dst_arr: *mut u8, ndx: usize) {
                let old_src_size = size_(this);
                let old_dst_size = size_(dst_arr);
                let n_to_move = old_src_size - ndx;

                arr(dst_arr).alloc(required_bytes(old_dst_size + n_to_move), 1); // Throws

                let last_in_dst = pos((old_dst_size + n_to_move).wrapping_sub(1));
                let first_in_dst = pos(old_dst_size.wrapping_sub(1));
                if last_in_dst.base_byte != first_in_dst.base_byte {
                    *arr(dst_arr).data().add(last_in_dst.base_byte) = 0;
                }

                for i in 0..n_to_move {
                    let src = pos(ndx + i);
                    let dst = pos(old_dst_size + i);
                    set_value(dst_arr, dst, value_ptr(this, src));
                    set_null_bit(dst_arr, dst, null_bit(this, src));
                }

                truncate(this, ndx);
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "5clearEv")]
            pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
                truncate(this, 0);
            }

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "8truncateEm")]
            pub unsafe extern "C-unwind" fn truncate(this: *mut u8, ndx: usize) {
                arr(this).truncate(required_bytes(ndx));
            }

            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "10find_firstERKS1_mm")]
            pub unsafe extern "C" fn find_first(this: *const u8, value: *const u8, start: usize, mut end: usize) -> usize {
                let sz = size_(this);
                if end == usize::MAX {
                    end = sz;
                }
                for i in start..end {
                    let p = pos(i);
                    if !null_bit(this, p) && eq_value(value_ptr(this, p), value) {
                        return i;
                    }
                }
                NPOS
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
            #[export_name = concat!("_ZNK5realm15ArrayFixedBytes", $tag, "12is_valid_ndxEm")]
            pub unsafe extern "C" fn is_valid_ndx(this: *const u8, ndx: usize) -> bool {
                let vptr = *(this as *const *const u8);
                let f: unsafe extern "C" fn(*const u8, usize, usize) -> usize =
                    core::mem::transmute(*(vptr.add(CALC_BYTE_LEN_VOFF) as *const *const u8));
                f(this, ndx, 0) <= arr(this).size()
            }

            // ---------------------------------------------------------------
            // ArrayFixedBytesNull
            //
            // `const std::optional<T>&` is a pointer to {T value; bool engaged}.
            // ---------------------------------------------------------------

            #[inline]
            unsafe fn engaged(opt: *const u8) -> bool {
                *opt.add(N) != 0
            }

            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "C2ERNS_9AllocatorE")]
            pub unsafe extern "C" fn null_ctor_base(this: *mut u8, alloc: *const u8) {
                // Fields the C++ leaves indeterminate (m_ref, bounds) are zero here.
                core::ptr::write_bytes(this, 0, OBJECT_SIZE);
                let vt = NULL_VTABLE.as_ptr().cast::<u8>();
                *(this as *mut *const u8) = vt.add(0x10);
                *(this.add(ARRAY_BASE) as *mut *const u8) = vt.add(0x60);
                *(this.add(PARENT_BASE) as *mut *const u8) = vt.add(0xa0);
                *(this.add(ARRAY_BASE + L::Array_m_alloc) as *mut *const u8) = alloc;
            }

            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "C1ERNS_9AllocatorE")]
            pub unsafe extern "C" fn null_ctor_complete(this: *mut u8, alloc: *const u8) {
                null_ctor_base(this, alloc);
            }

            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "3setEmRKSt8optionalIS1_E")]
            pub unsafe extern "C-unwind" fn null_set(this: *mut u8, ndx: usize, value: *const u8) {
                if engaged(value) {
                    set(this, ndx, value);
                } else {
                    null_set_null(this, ndx);
                }
            }

            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "3addERKSt8optionalIS1_E")]
            pub unsafe extern "C-unwind" fn null_add(this: *mut u8, value: *const u8) {
                null_insert(this, size_(this), value);
            }

            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "6insertEmRKSt8optionalIS1_E")]
            pub unsafe extern "C-unwind" fn null_insert(this: *mut u8, ndx: usize, value: *const u8) {
                if engaged(value) {
                    insert(this, ndx, value);
                } else {
                    insert(this, ndx, SENTINEL.as_ptr());
                    null_set_null(this, ndx);
                }
            }

            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "8set_nullEm")]
            pub unsafe extern "C-unwind" fn null_set_null(this: *mut u8, ndx: usize) {
                arr(this).copy_on_write();
                let p = pos(ndx);
                set_value(this, p, SENTINEL.as_ptr());
                set_null_bit(this, p, true);
            }

            #[export_name = concat!("_ZNK5realm19ArrayFixedBytesNull", $tag, "7get_anyEm")]
            pub unsafe extern "C" fn null_get_any(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
                let p = pos(ndx);
                if null_bit(this, p) {
                    ret.add(L::Mixed_m_type).cast::<u32>().write(0);
                } else {
                    ret.add(L::Mixed_m_type).cast::<u32>().write($mixed_type);
                    core::ptr::copy_nonoverlapping(value_ptr(this, p), ret.add($mixed_val), N);
                }
                ret
            }

            #[export_name = concat!("_ZNK5realm19ArrayFixedBytesNull", $tag, "10find_firstERKSt8optionalIS1_Emm")]
            pub unsafe extern "C" fn null_find_first(this: *const u8, value: *const u8, begin: usize, end: usize) -> usize {
                if engaged(value) {
                    find_first(this, value, begin, end)
                } else {
                    null_find_first_null(this, begin, end)
                }
            }

            #[export_name = concat!("_ZNK5realm19ArrayFixedBytesNull", $tag, "15find_first_nullEmm")]
            pub unsafe extern "C" fn null_find_first_null(this: *const u8, start: usize, mut end: usize) -> usize {
                let sz = size_(this);
                if end == usize::MAX {
                    end = sz;
                }

                let mut ndx = start;
                let mut bit_ptr = arr(this).data().add(pos(ndx).base_byte) as *const u8;
                let mut offset = ndx % 8;

                // Look at the bit vector at the start of each block.
                while ndx < end {
                    // `uint8_t(*bit_ptr >> offset)` on a (signed) char
                    let bit_vec = ((*bit_ptr as i8 as i32) >> offset) as u8;
                    if bit_vec != 0 {
                        ndx += bit_vec.trailing_zeros() as usize;
                        return if ndx >= end { NPOS } else { ndx };
                    }
                    ndx += 8 - offset;
                    bit_ptr = bit_ptr.add(BLOCK);
                    offset = 0; // offset only used during first pass of loop.
                }
                NPOS
            }

            // ---------------------------------------------------------------
            // Destructors and thunks. Both classes' destructors store the BASE
            // class's primary vptr and tail-call ~ArrayPayload (what GCC emitted).
            // ---------------------------------------------------------------

            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "D2Ev")]
            pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
                *(this as *mut *const u8) = VTABLE.as_ptr().cast::<u8>().wrapping_add(16);
                array_payload_d2(this);
            }
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "D1Ev")]
            pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
                dtor_d2(this);
            }
            #[export_name = concat!("_ZN5realm15ArrayFixedBytes", $tag, "D0Ev")]
            pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
                dtor_d1(this);
                operator_delete_sized(this, OBJECT_SIZE);
            }
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "D2Ev")]
            pub unsafe extern "C" fn null_dtor_d2(this: *mut u8) {
                dtor_d2(this);
            }
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "D1Ev")]
            pub unsafe extern "C" fn null_dtor_d1(this: *mut u8) {
                dtor_d2(this);
            }
            #[export_name = concat!("_ZN5realm19ArrayFixedBytesNull", $tag, "D0Ev")]
            pub unsafe extern "C" fn null_dtor_d0(this: *mut u8) {
                dtor_d2(this);
                operator_delete_sized(this, OBJECT_SIZE);
            }

            #[export_name = concat!("_ZThn8_N5realm15ArrayFixedBytes", $tag, "D1Ev")]
            pub unsafe extern "C" fn thunk8_d1(this: *mut u8) { dtor_d1(this.sub(ARRAY_BASE)); }
            #[export_name = concat!("_ZThn8_N5realm15ArrayFixedBytes", $tag, "D0Ev")]
            pub unsafe extern "C" fn thunk8_d0(this: *mut u8) { dtor_d0(this.sub(ARRAY_BASE)); }
            #[export_name = concat!("_ZThn64_N5realm15ArrayFixedBytes", $tag, "D1Ev")]
            pub unsafe extern "C" fn thunk64_d1(this: *mut u8) { dtor_d1(this.sub(PARENT_BASE)); }
            #[export_name = concat!("_ZThn64_N5realm15ArrayFixedBytes", $tag, "D0Ev")]
            pub unsafe extern "C" fn thunk64_d0(this: *mut u8) { dtor_d0(this.sub(PARENT_BASE)); }
            #[export_name = concat!("_ZThn8_N5realm19ArrayFixedBytesNull", $tag, "D1Ev")]
            pub unsafe extern "C" fn null_thunk8_d1(this: *mut u8) { null_dtor_d1(this.sub(ARRAY_BASE)); }
            #[export_name = concat!("_ZThn8_N5realm19ArrayFixedBytesNull", $tag, "D0Ev")]
            pub unsafe extern "C" fn null_thunk8_d0(this: *mut u8) { null_dtor_d0(this.sub(ARRAY_BASE)); }
            #[export_name = concat!("_ZThn64_N5realm19ArrayFixedBytesNull", $tag, "D1Ev")]
            pub unsafe extern "C" fn null_thunk64_d1(this: *mut u8) { null_dtor_d1(this.sub(PARENT_BASE)); }
            #[export_name = concat!("_ZThn64_N5realm19ArrayFixedBytesNull", $tag, "D0Ev")]
            pub unsafe extern "C" fn null_thunk64_d0(this: *mut u8) { null_dtor_d0(this.sub(PARENT_BASE)); }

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
    mixed_val = L::Mixed_id_val;

    /// `std::optional<ObjectId> get(size_t) const noexcept` — 13 bytes in
    /// rax:rdx; engaged flag is byte 12 (bit 32 of rdx). A disengaged result's
    /// value bytes are indeterminate in C++; zero here.
    #[export_name = "_ZNK5realm19ArrayFixedBytesNullINS_8ObjectIdELi12EE3getEm"]
    pub unsafe extern "C" fn null_get(this: *const u8, ndx: usize) -> R2 {
        let p = pos(ndx);
        if null_bit(this, p) {
            return R2 { lo: 0, hi: 0 };
        }
        let r = pack(value_ptr(this, p), N);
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
    mixed_val = L::Mixed_uuid_val;

    /// `std::optional<UUID> get(size_t) const noexcept` — 17 bytes, returned
    /// through sret. A disengaged result writes only the flag (byte 16).
    #[export_name = "_ZNK5realm19ArrayFixedBytesNullINS_4UUIDELi16EE3getEm"]
    pub unsafe extern "C" fn null_get(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
        let p = pos(ndx);
        if null_bit(this, p) {
            *ret.add(N) = 0;
        } else {
            *ret.add(N) = 1;
            core::ptr::copy_nonoverlapping(value_ptr(this, p), ret, N);
        }
        ret
    }

    /// `static constexpr std::optional<UUID> default_value(bool nullable)`
    #[export_name = "_ZN5realm19ArrayFixedBytesNullINS_4UUIDELi16EE13default_valueEb"]
    pub unsafe extern "C" fn null_default_value(ret: *mut u8, nullable: u32) -> *mut u8 {
        // GCC leaves the upper bits of narrow argument registers undefined.
        let nullable: bool = nullable as u8 != 0;
        if nullable {
            *ret.add(N) = 0;
        } else {
            core::ptr::write_bytes(ret, 0, N);
            *ret.add(N) = 1;
        }
        ret
    }
}

const _: () = assert!(core::mem::size_of::<[Slot; 24]>() == 0xc0);
const _: () = assert!(object_id::TYPEINFO_NAME.len() == 0x2e && object_id::NULL_TYPEINFO_NAME.len() == 0x32);
const _: () = assert!(uuid::TYPEINFO_NAME.len() == 0x2a && uuid::NULL_TYPEINFO_NAME.len() == 0x2e);
const _: () = assert!(L::OPTIONAL_OBJECTID_SIZE == 13 && L::OPTIONAL_UUID_SIZE == 17);
const _: () = assert!(L::ObjectId_SIZE == 12 && L::UUID_SIZE == 16);
