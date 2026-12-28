//! The header-inline members of the cluster leaf arrays that query.o was the
//! last linked object to emit (`ArrayBool`, `ArrayBoolNull`, `ArrayIntNull`,
//! `BasicArray<float|double>`, `ArrayKeyBase<1>`, `ArrayKey`, `ArrayBacklink`,
//! `ArrayList`, `ArrayMixed`, `ArrayTimestamp`), plus `Array::get_child_ref` /
//! `update_child_ref` and `ArrayPayload::need_spec` / `set_spec`.
//!
//! Three shapes, by base layout:
//! - `Array`-derived (`ArrayBool`, `ArrayBoolNull`, `ArrayIntNull`): `Node` at
//!   0, `ArrayParent` at 56, `ArrayPayload` at 112; 120 bytes.
//! - `BasicArray<T>`: `Node` at 0, `ArrayPayload` at 56; 64 bytes.
//! - `ArrayPayload` first, then an `Array` base at 8 (`ArrayKeyBase<1>`,
//!   `ArrayKey`, `ArrayBacklink`, `ArrayList`, `ArrayMixed`,
//!   `ArrayTimestamp`), whose `ArrayParent` lands at 64.
//!
//! Destructors store the class's vptrs (as GCC does) before the base
//! destructors run; `Mixed` results write only the bytes GCC writes.

use crate::abi::array::{get_size_from_header, translate, ArrayPtr, MemRef};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::operator_delete;
use crate::array::{init_from_mem as array_init_from_mem, set as array_set};
use crate::array_mixed::init_from_mem as array_mixed_init_from_mem;
use crate::array_timestamp::init_from_mem as array_timestamp_init_from_mem;
use crate::node::array_payload_d2 as payload_d2;

extern "C" {
    #[link_name = "_ZTVN5realm9ArrayBoolE"]
    static VT_ARRAY_BOOL: [usize; 0];
    #[link_name = "_ZTVN5realm12ArrayIntNullE"]
    static VT_ARRAY_INT_NULL: [usize; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIfEE"]
    static VT_BASIC_FLOAT: [usize; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIdEE"]
    static VT_BASIC_DOUBLE: [usize; 0];
    #[link_name = "_ZTVN5realm12ArrayKeyBaseILi1EEE"]
    static VT_ARRAY_KEY_BASE: [usize; 0];
    #[link_name = "_ZTVN5realm13ArrayBacklinkE"]
    static VT_ARRAY_BACKLINK: [usize; 0];
    #[link_name = "_ZTVN5realm9ArrayListE"]
    static VT_ARRAY_LIST: [usize; 0];
    #[link_name = "_ZTVN5realm10ArrayMixedE"]
    static VT_ARRAY_MIXED: [usize; 0];
    #[link_name = "_ZTVN5realm14ArrayTimestampE"]
    static VT_ARRAY_TIMESTAMP: [usize; 0];
}

const NODE_ALLOC: usize = 0x18;
const NODE_PARENT: usize = 0x28;
const NODE_NDX_IN_PARENT: usize = 0x30;
/// The `Array` base of the payload-first classes.
const ARRAY_BASE: usize = 8;
const PARENT_BASE: usize = L::Array_ARRAYPARENT_BASE;
const PAYLOAD_BASE: usize = L::Array_SIZE;
const BASIC_PAYLOAD: usize = L::Node_SIZE;
const BASIC_SIZE: usize = 0x40;
const ARRAY_DERIVED_SIZE: usize = 0x78;
const _: () = assert!(PARENT_BASE == 0x38 && PAYLOAD_BASE == 0x70 && BASIC_PAYLOAD == 0x38);
const _: () = assert!(L::ArrayTimestamp_SIZE == 0x168 && L::ArrayMixed_SIZE == 0x438 && L::ArrayMixed_m_strings == 0x1c8);
const _: () = assert!(L::ArrayTimestamp_m_seconds == 0x78 && L::ArrayTimestamp_m_nanoseconds == 0xf0);

/// `Mixed` type tags (`DataType + 1`).
const M_INT: u32 = 1;
const M_BOOL: u32 = 2;
const M_TIMESTAMP: u32 = 9;
const M_FLOAT: u32 = 10;
const M_DOUBLE: u32 = 11;
const M_LINK: u32 = 13;

#[inline]
fn vt(v: *const [usize; 0], off: usize) -> *const u8 {
    v.cast::<u8>().wrapping_add(off)
}
#[inline]
/// # Safety
/// `p + off` holds a writable (maybe unaligned) `T`.
unsafe fn st<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (p.add(off) as *mut T).write_unaligned(v)
    }
}

/// `Node::set_parent` at the `Node` base `node`.
#[inline]
///
/// # Safety
/// `node` points to a live `Node`; `parent` is null or a live `ArrayParent`.
unsafe fn set_parent_at(node: *mut u8, parent: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        st(node, NODE_PARENT, parent);
        st(node, NODE_NDX_IN_PARENT, ndx as u32);
    }
}
/// `Array::init_from_ref(ref)` on the `Array` at `a`.
#[inline]
///
/// # Safety
/// `a` points to a live `Array` with its allocator set; `r` is a valid ref in that allocator.
unsafe fn array_init_from_ref(a: *mut u8, r: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let header = translate(*(a.add(NODE_ALLOC) as *const *const u8), r);
        array_init_from_mem(a, MemRef { addr: header, r#ref: r });
    }
}

// --- Array -----------------------------------------------------------------

/// `ref_type Array::get_child_ref(size_t) const noexcept`
#[export_name = "_ZNK5realm5Array13get_child_refEm"]
///
/// # Safety
/// `this` points to an initialized `Array` (a thunk: the base subobject it adjusts from) with child refs; `ndx` is less than its size.
pub unsafe extern "C-unwind" fn get_child_ref(this: *mut u8, ndx: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ArrayPtr(this).get(ndx) as usize
    }
}
/// `void Array::update_child_ref(size_t, ref_type)`
#[export_name = "_ZN5realm5Array16update_child_refEmm"]
///
/// # Safety
/// `this` points to an initialized, writable `Array` (a thunk: the base subobject it adjusts from) with child refs; `ndx` is less than its size.
pub unsafe extern "C-unwind" fn update_child_ref(this: *mut u8, ndx: usize, r: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        array_set(this, ndx, r as i64)
    }
}
#[export_name = "_ZThn56_NK5realm5Array13get_child_refEm"]
/// # Safety
/// `this` points to an initialized `Array` (a thunk: the base subobject it adjusts from) with child refs; `ndx` is less than its size.
pub unsafe extern "C-unwind" fn thunk_get_child_ref(this: *mut u8, ndx: usize) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        get_child_ref(this.sub(PARENT_BASE), ndx)
    }
}
#[export_name = "_ZThn56_N5realm5Array16update_child_refEmm"]
/// # Safety
/// `this` points to an initialized, writable `Array` (a thunk: the base subobject it adjusts from) with child refs; `ndx` is less than its size.
pub unsafe extern "C-unwind" fn thunk_update_child_ref(this: *mut u8, ndx: usize, r: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        update_child_ref(this.sub(PARENT_BASE), ndx, r)
    }
}

// --- ArrayPayload ----------------------------------------------------------

/// `bool ArrayPayload::need_spec() const`
#[export_name = "_ZNK5realm12ArrayPayload9need_specEv"]
pub extern "C" fn need_spec(_this: *const u8) -> bool {
    false
}
/// `void ArrayPayload::set_spec(Spec*, size_t) const`
#[export_name = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm"]
pub extern "C" fn set_spec(_this: *const u8, _spec: *mut u8, _ndx: usize) {}

// --- ArrayIntNull ----------------------------------------------------------

/// `util::Optional<int64_t> ArrayIntNull::get(size_t) const noexcept`:
/// element 0 holds the null value.
#[export_name = "_ZNK5realm12ArrayIntNull3getEm"]
///
/// # Safety
/// `this` points to an initialized `ArrayIntNull`; `ndx` is less than its size.
pub unsafe extern "C-unwind" fn int_null_get(this: *mut u8, ndx: usize) -> OptI64Ret {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = ArrayPtr(this).get(ndx + 1);
        let null = ArrayPtr(this).get(0);
        if v == null {
            OptI64Ret { value: 0, engaged: 0 }
        } else {
            OptI64Ret { value: v, engaged: 1 }
        }
    }
}
/// `std::optional<int64_t>` returned in `rax:rdx` (`rdx`'s low byte is the
/// engaged flag; GCC leaves the value word stale when disengaged, which no
/// caller reads).
#[repr(C)]
pub struct OptI64Ret {
    pub value: i64,
    pub engaged: u64,
}

/// The `Array`-derived leaves' three vptrs, then `~ArrayPayload`.
///
/// # Safety
/// `this` points to a live `Array`-derived leaf whose vtable group is `v`, not used again.
unsafe fn array_derived_d2(this: *mut u8, v: *const [usize; 0]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        st(this, 0, vt(v, 0x10));
        st(this, PARENT_BASE, vt(v, 0x68));
        st(this, PAYLOAD_BASE, vt(v, 0x98));
        payload_d2(this.add(PAYLOAD_BASE));
    }
}

macro_rules! array_derived {
    ($vt:ident, $d1:literal, $d0:literal, $t56d1:literal, $t56d0:literal, $t112d1:literal, $t112d0:literal) => {
        const _: () = {
            #[export_name = $d1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    array_derived_d2(this, &raw const $vt)
                }
            }
            #[export_name = $d0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    array_derived_d2(this, &raw const $vt);
                    operator_delete(this, ARRAY_DERIVED_SIZE);
                }
            }
            #[export_name = $t56d1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t56d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d1(this.sub(PARENT_BASE))
                }
            }
            #[export_name = $t56d0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t56d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d0(this.sub(PARENT_BASE))
                }
            }
            #[export_name = $t112d1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t112d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d1(this.sub(PAYLOAD_BASE))
                }
            }
            #[export_name = $t112d0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t112d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d0(this.sub(PAYLOAD_BASE))
                }
            }
        };
    };
}
array_derived!(VT_ARRAY_INT_NULL, "_ZN5realm12ArrayIntNullD1Ev", "_ZN5realm12ArrayIntNullD0Ev",
    "_ZThn56_N5realm12ArrayIntNullD1Ev", "_ZThn56_N5realm12ArrayIntNullD0Ev",
    "_ZThn112_N5realm12ArrayIntNullD1Ev", "_ZThn112_N5realm12ArrayIntNullD0Ev");
array_derived!(VT_ARRAY_BOOL, "_ZN5realm9ArrayBoolD1Ev", "_ZN5realm9ArrayBoolD0Ev",
    "_ZThn56_N5realm9ArrayBoolD1Ev", "_ZThn56_N5realm9ArrayBoolD0Ev",
    "_ZThn112_N5realm9ArrayBoolD1Ev", "_ZThn112_N5realm9ArrayBoolD0Ev");
// `~ArrayBoolNull` is `~ArrayBool` (GCC drops ArrayBoolNull's own vptr stores).
array_derived!(VT_ARRAY_BOOL, "_ZN5realm13ArrayBoolNullD1Ev", "_ZN5realm13ArrayBoolNullD0Ev",
    "_ZThn56_N5realm13ArrayBoolNullD1Ev", "_ZThn56_N5realm13ArrayBoolNullD0Ev",
    "_ZThn112_N5realm13ArrayBoolNullD1Ev", "_ZThn112_N5realm13ArrayBoolNullD0Ev");

/// `void ArrayIntNull::set_parent(ArrayParent*, size_t)` (and ArrayBool's).
#[export_name = "_ZN5realm12ArrayIntNull10set_parentEPNS_11ArrayParentEm"]
///
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
pub unsafe extern "C-unwind" fn int_null_set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_parent_at(this, parent, ndx)
    }
}
#[export_name = "_ZThn112_N5realm12ArrayIntNull10set_parentEPNS_11ArrayParentEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
pub unsafe extern "C-unwind" fn t_int_null_set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        int_null_set_parent(this.sub(PAYLOAD_BASE), parent, ndx)
    }
}
#[export_name = "_ZN5realm9ArrayBool10set_parentEPNS_11ArrayParentEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
pub unsafe extern "C-unwind" fn bool_set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_parent_at(this, parent, ndx)
    }
}
#[export_name = "_ZThn112_N5realm9ArrayBool10set_parentEPNS_11ArrayParentEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
pub unsafe extern "C-unwind" fn t_bool_set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bool_set_parent(this.sub(PAYLOAD_BASE), parent, ndx)
    }
}
/// `void ArrayBool::init_from_ref(ref_type)`
#[export_name = "_ZN5realm9ArrayBool13init_from_refEm"]
///
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), with its allocator set; `r` is a valid ref in that allocator.
pub unsafe extern "C-unwind" fn bool_init_from_ref(this: *mut u8, r: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        array_init_from_ref(this, r)
    }
}
#[export_name = "_ZThn112_N5realm9ArrayBool13init_from_refEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), with its allocator set; `r` is a valid ref in that allocator.
pub unsafe extern "C-unwind" fn t_bool_init_from_ref(this: *mut u8, r: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bool_init_from_ref(this.sub(PAYLOAD_BASE), r)
    }
}
/// `Mixed ArrayBool::get_any(size_t) const`
#[export_name = "_ZNK5realm9ArrayBool7get_anyEm"]
///
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn bool_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = ArrayPtr(this).get(ndx);
        st(ret, 0, M_BOOL);
        st(ret, 8, (v != 0) as u8);
        ret
    }
}
#[export_name = "_ZThn112_NK5realm9ArrayBool7get_anyEm"]
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn t_bool_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bool_get_any(ret, this.sub(PAYLOAD_BASE), ndx)
    }
}
/// `Mixed ArrayBoolNull::get_any(size_t) const`: 3 is the null pattern.
#[export_name = "_ZNK5realm13ArrayBoolNull7get_anyEm"]
///
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn bool_null_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = ArrayPtr(this).get(ndx);
        if v == 3 {
            st(ret, 0, 0u32);
        } else {
            st(ret, 0, M_BOOL);
            st(ret, 8, (v != 0) as u8);
        }
        ret
    }
}
#[export_name = "_ZThn112_NK5realm13ArrayBoolNull7get_anyEm"]
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn t_bool_null_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        bool_null_get_any(ret, this.sub(PAYLOAD_BASE), ndx)
    }
}

// --- BasicArray<T> -----------------------------------------------------------

macro_rules! basic_array {
    ($t:ty, $vt:ident, $mixed:expr, $null:expr, $bits:ty, [$sp:literal, $ifr:literal, $d1:literal, $d0:literal,
     $ga:literal, $cbl:literal, $cic:literal, $tsp:literal, $tifr:literal, $td1:literal, $td0:literal, $tga:literal]) => {
        const _: () = {
            const W: usize = core::mem::size_of::<$t>();
            #[export_name = $sp]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
            pub unsafe extern "C-unwind" fn set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    set_parent_at(this, parent, ndx)
                }
            }
            /// `init_from_ref`: `init_from_mem` inlined (no width, size from the header).
            #[export_name = $ifr]
            ///
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), with its allocator set; `r` is a valid ref in that allocator.
            pub unsafe extern "C-unwind" fn init_from_ref(this: *mut u8, r: usize) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    let header = translate(*(this.add(NODE_ALLOC) as *const *const u8), r);
                    st(this, 0x10, r);
                    st(this, 0x08, header.add(8));
                    st(this, 0x20, get_size_from_header(header));
                }
            }
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            unsafe fn d2(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    st(this, 0, vt(&raw const $vt, 0x10));
                    st(this, BASIC_PAYLOAD, vt(&raw const $vt, 0x58));
                    payload_d2(this.add(BASIC_PAYLOAD));
                }
            }
            #[export_name = $d1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d2(this)
                }
            }
            #[export_name = $d0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d2(this);
                    operator_delete(this, BASIC_SIZE);
                }
            }
            /// `get_any`: `Mixed(T)`, null for the null bit pattern.
            #[export_name = $ga]
            ///
            /// # Safety
            /// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
            pub unsafe extern "C-unwind" fn get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    let data = *(this.add(0x08) as *const *const $bits);
                    let v = *data.add(ndx);
                    if v == $null {
                        st(ret, 0, 0u32);
                    } else {
                        st(ret, 8, v);
                        st(ret, 0, $mixed);
                    }
                    ret
                }
            }
            #[export_name = $cbl]
            pub extern "C" fn calc_byte_len(_this: *const u8, num_items: usize, _width: usize) -> usize {
                num_items.wrapping_mul(W).wrapping_add(8)
            }
            #[export_name = $cic]
            pub extern "C" fn calc_item_count(_this: *const u8, bytes: usize, _width: usize) -> usize {
                bytes.wrapping_sub(8) / W
            }
            #[export_name = $tsp]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
            pub unsafe extern "C-unwind" fn t_set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    set_parent(this.sub(BASIC_PAYLOAD), parent, ndx)
                }
            }
            #[export_name = $tifr]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), with its allocator set; `r` is a valid ref in that allocator.
            pub unsafe extern "C-unwind" fn t_init_from_ref(this: *mut u8, r: usize) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    init_from_ref(this.sub(BASIC_PAYLOAD), r)
                }
            }
            #[export_name = $td1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t_d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d1(this.sub(BASIC_PAYLOAD))
                }
            }
            #[export_name = $td0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t_d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d0(this.sub(BASIC_PAYLOAD))
                }
            }
            #[export_name = $tga]
            /// # Safety
            /// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
            pub unsafe extern "C-unwind" fn t_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    get_any(ret, this.sub(BASIC_PAYLOAD), ndx)
                }
            }
        };
    };
}
basic_array!(f32, VT_BASIC_FLOAT, M_FLOAT, 0x7fc0_00aau32, u32, [
    "_ZN5realm10BasicArrayIfE10set_parentEPNS_11ArrayParentEm", "_ZN5realm10BasicArrayIfE13init_from_refEm",
    "_ZN5realm10BasicArrayIfED1Ev", "_ZN5realm10BasicArrayIfED0Ev", "_ZNK5realm10BasicArrayIfE7get_anyEm",
    "_ZNK5realm10BasicArrayIfE13calc_byte_lenEmm", "_ZNK5realm10BasicArrayIfE15calc_item_countEmm",
    "_ZThn56_N5realm10BasicArrayIfE10set_parentEPNS_11ArrayParentEm", "_ZThn56_N5realm10BasicArrayIfE13init_from_refEm",
    "_ZThn56_N5realm10BasicArrayIfED1Ev", "_ZThn56_N5realm10BasicArrayIfED0Ev", "_ZThn56_NK5realm10BasicArrayIfE7get_anyEm"]);
basic_array!(f64, VT_BASIC_DOUBLE, M_DOUBLE, 0x7ff8_0000_0000_00aau64, u64, [
    "_ZN5realm10BasicArrayIdE10set_parentEPNS_11ArrayParentEm", "_ZN5realm10BasicArrayIdE13init_from_refEm",
    "_ZN5realm10BasicArrayIdED1Ev", "_ZN5realm10BasicArrayIdED0Ev", "_ZNK5realm10BasicArrayIdE7get_anyEm",
    "_ZNK5realm10BasicArrayIdE13calc_byte_lenEmm", "_ZNK5realm10BasicArrayIdE15calc_item_countEmm",
    "_ZThn56_N5realm10BasicArrayIdE10set_parentEPNS_11ArrayParentEm", "_ZThn56_N5realm10BasicArrayIdE13init_from_refEm",
    "_ZThn56_N5realm10BasicArrayIdED1Ev", "_ZThn56_N5realm10BasicArrayIdED0Ev", "_ZThn56_NK5realm10BasicArrayIdE7get_anyEm"]);

// --- payload-first leaves -----------------------------------------------------

/// `set_parent` / `init_from_ref` forwarding to the `Array` base at 8.
macro_rules! payload_first_array {
    ($sp:literal, $ifr:literal) => {
        const _: () = {
            #[export_name = $sp]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
            pub unsafe extern "C-unwind" fn set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    set_parent_at(this.add(ARRAY_BASE), parent, ndx)
                }
            }
            #[export_name = $ifr]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), with its allocator set; `r` is a valid ref in that allocator.
            pub unsafe extern "C-unwind" fn init_from_ref(this: *mut u8, r: usize) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    array_init_from_ref(this.add(ARRAY_BASE), r)
                }
            }
        };
    };
}
payload_first_array!("_ZN5realm12ArrayKeyBaseILi1EE10set_parentEPNS_11ArrayParentEm",
    "_ZN5realm12ArrayKeyBaseILi1EE13init_from_refEm");
payload_first_array!("_ZN5realm13ArrayBacklink10set_parentEPNS_11ArrayParentEm", "_ZN5realm13ArrayBacklink13init_from_refEm");
payload_first_array!("_ZN5realm9ArrayList10set_parentEPNS_11ArrayParentEm", "_ZN5realm9ArrayList13init_from_refEm");

#[export_name = "_ZN5realm10ArrayMixed10set_parentEPNS_11ArrayParentEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
pub unsafe extern "C-unwind" fn mixed_set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_parent_at(this.add(ARRAY_BASE), parent, ndx)
    }
}
#[export_name = "_ZN5realm10ArrayMixed13init_from_refEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), with its allocator set; `r` is a valid ref in that allocator.
pub unsafe extern "C-unwind" fn mixed_init_from_ref(this: *mut u8, r: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let header = translate(*(this.add(ARRAY_BASE + NODE_ALLOC) as *const *const u8), r);
        array_mixed_init_from_mem(this, MemRef { addr: header, r#ref: r });
    }
}
#[export_name = "_ZN5realm14ArrayTimestamp10set_parentEPNS_11ArrayParentEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from); `parent` is null or a live `ArrayParent`.
pub unsafe extern "C-unwind" fn timestamp_set_parent(this: *mut u8, parent: *mut u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_parent_at(this.add(ARRAY_BASE), parent, ndx)
    }
}
#[export_name = "_ZN5realm14ArrayTimestamp13init_from_refEm"]
/// # Safety
/// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), with its allocator set; `r` is a valid ref in that allocator.
pub unsafe extern "C-unwind" fn timestamp_init_from_ref(this: *mut u8, r: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let header = translate(*(this.add(ARRAY_BASE + NODE_ALLOC) as *const *const u8), r);
        array_timestamp_init_from_mem(this, MemRef { addr: header, r#ref: r });
    }
}

/// The payload-first leaves' destructors: `own` destroys what the class adds
/// after storing its vptrs; then `~ArrayPayload` on the object itself.
macro_rules! payload_first_dtors {
    ($own:expr, $size:expr, [$d1:literal, $d0:literal, $t8d1:literal, $t8d0:literal, $t64d1:literal, $t64d0:literal]) => {
        const _: () = {
            #[export_name = $d1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    let own: unsafe fn(*mut u8) = $own;
                    own(this);
                    payload_d2(this);
                }
            }
            #[export_name = $d0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d1(this);
                    operator_delete(this, $size);
                }
            }
            #[export_name = $t8d1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t8d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d1(this.sub(ARRAY_BASE))
                }
            }
            #[export_name = $t8d0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t8d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d0(this.sub(ARRAY_BASE))
                }
            }
            #[export_name = $t64d1]
            /// # Safety
            /// `this` points to a live accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t64d1(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d1(this.sub(ARRAY_BASE + PARENT_BASE))
                }
            }
            #[export_name = $t64d0]
            /// # Safety
            /// `this` points to a live, `operator new`-allocated accessor of this class (a thunk: the base subobject it adjusts from), not used again.
            pub unsafe extern "C-unwind" fn t64d0(this: *mut u8) {
                // SAFETY: the caller guarantees the pointers (see `# Safety`).
                unsafe {
                    d0(this.sub(ARRAY_BASE + PARENT_BASE))
                }
            }
        };
    };
}
/// # Safety
/// `this` points to a live leaf of that class, being destroyed.
unsafe fn key_base_own(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        st(this, 0, vt(&raw const VT_ARRAY_KEY_BASE, 0x10));
    }
}
/// # Safety
/// `this` points to a live leaf of that class, being destroyed.
unsafe fn backlink_own(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        st(this, 0, vt(&raw const VT_ARRAY_BACKLINK, 0x10));
    }
}
/// # Safety
/// `this` points to a live leaf of that class, being destroyed.
unsafe fn list_own(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        st(this, 0, vt(&raw const VT_ARRAY_LIST, 0x10));
    }
}
/// The three vptrs of a payload-first class with an `Array` base.
///
/// # Safety
/// `this` points to a payload-first leaf whose vtable group is `v`.
unsafe fn three_vptrs(this: *mut u8, v: *const [usize; 0]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        st(this, 0, vt(v, 0x10));
        st(this, ARRAY_BASE, vt(v, 0x58));
        st(this, ARRAY_BASE + PARENT_BASE, vt(v, 0x98));
    }
}
/// `~ArrayMixed`: its members other than `m_strings` are plain `Array`s.
///
/// # Safety
/// `this` points to a live `ArrayMixed`, being destroyed.
unsafe fn mixed_own(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        three_vptrs(this, &raw const VT_ARRAY_MIXED);
        crate::array_string::rtti::dtor_d2(this.add(L::ArrayMixed_m_strings));
    }
}
/// `~ArrayTimestamp`: `m_nanoseconds`, then `m_seconds`.
///
/// # Safety
/// `this` points to a live `ArrayTimestamp`, being destroyed.
unsafe fn timestamp_own(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        three_vptrs(this, &raw const VT_ARRAY_TIMESTAMP);
        crate::array_integer::rtti::dtor_d2(this.add(L::ArrayTimestamp_m_nanoseconds));
        array_derived_d2(this.add(L::ArrayTimestamp_m_seconds), &raw const VT_ARRAY_INT_NULL);
    }
}
payload_first_dtors!(key_base_own, ARRAY_DERIVED_SIZE, ["_ZN5realm12ArrayKeyBaseILi1EED1Ev",
    "_ZN5realm12ArrayKeyBaseILi1EED0Ev", "_ZThn8_N5realm12ArrayKeyBaseILi1EED1Ev", "_ZThn8_N5realm12ArrayKeyBaseILi1EED0Ev",
    "_ZThn64_N5realm12ArrayKeyBaseILi1EED1Ev", "_ZThn64_N5realm12ArrayKeyBaseILi1EED0Ev"]);
// `~ArrayKey` is `~ArrayKeyBase<1>`.
payload_first_dtors!(key_base_own, ARRAY_DERIVED_SIZE, ["_ZN5realm8ArrayKeyD1Ev", "_ZN5realm8ArrayKeyD0Ev",
    "_ZThn8_N5realm8ArrayKeyD1Ev", "_ZThn8_N5realm8ArrayKeyD0Ev", "_ZThn64_N5realm8ArrayKeyD1Ev",
    "_ZThn64_N5realm8ArrayKeyD0Ev"]);
payload_first_dtors!(backlink_own, ARRAY_DERIVED_SIZE, ["_ZN5realm13ArrayBacklinkD1Ev", "_ZN5realm13ArrayBacklinkD0Ev",
    "_ZThn8_N5realm13ArrayBacklinkD1Ev", "_ZThn8_N5realm13ArrayBacklinkD0Ev", "_ZThn64_N5realm13ArrayBacklinkD1Ev",
    "_ZThn64_N5realm13ArrayBacklinkD0Ev"]);
payload_first_dtors!(list_own, ARRAY_DERIVED_SIZE, ["_ZN5realm9ArrayListD1Ev", "_ZN5realm9ArrayListD0Ev",
    "_ZThn8_N5realm9ArrayListD1Ev", "_ZThn8_N5realm9ArrayListD0Ev", "_ZThn64_N5realm9ArrayListD1Ev",
    "_ZThn64_N5realm9ArrayListD0Ev"]);
payload_first_dtors!(mixed_own, L::ArrayMixed_SIZE, ["_ZN5realm10ArrayMixedD1Ev", "_ZN5realm10ArrayMixedD0Ev",
    "_ZThn8_N5realm10ArrayMixedD1Ev", "_ZThn8_N5realm10ArrayMixedD0Ev", "_ZThn64_N5realm10ArrayMixedD1Ev",
    "_ZThn64_N5realm10ArrayMixedD0Ev"]);
payload_first_dtors!(timestamp_own, L::ArrayTimestamp_SIZE, ["_ZN5realm14ArrayTimestampD1Ev",
    "_ZN5realm14ArrayTimestampD0Ev", "_ZThn8_N5realm14ArrayTimestampD1Ev", "_ZThn8_N5realm14ArrayTimestampD0Ev",
    "_ZThn64_N5realm14ArrayTimestampD1Ev", "_ZThn64_N5realm14ArrayTimestampD0Ev"]);

/// `Mixed ArrayKeyBase<1>::get_any(size_t) const`: `ObjKey(v - 1)`, null for 0.
#[export_name = "_ZNK5realm12ArrayKeyBaseILi1EE7get_anyEm"]
///
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn key_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = ArrayPtr(this.add(ARRAY_BASE)).get(ndx);
        if v == 0 {
            st(ret, 0, 0u32);
        } else {
            st(ret, 8, v.wrapping_sub(1));
            st(ret, 0, M_LINK);
        }
        ret
    }
}
/// `Mixed ArrayBacklink::get_any(size_t) const`: the raw slot as an int.
#[export_name = "_ZNK5realm13ArrayBacklink7get_anyEm"]
///
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn backlink_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let v = ArrayPtr(this.add(ARRAY_BASE)).get(ndx);
        st(ret, 0, M_INT);
        st(ret, 8, v);
        ret
    }
}
/// `Mixed ArrayList::get_any(size_t) const`: `{}`.
#[export_name = "_ZNK5realm9ArrayList7get_anyEm"]
///
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn list_get_any(ret: *mut u8, _this: *mut u8, _ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        st(ret, 0, 0u32);
        ret
    }
}
/// `Mixed ArrayMixed::get_any(size_t) const`
#[export_name = "_ZNK5realm10ArrayMixed7get_anyEm"]
///
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn mixed_get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::array_mixed::get(ret, this, ndx)
    }
}
/// `Mixed ArrayTimestamp::get_any(size_t) const`: `Timestamp{s, ns}` unless
/// the seconds slot is null.
#[export_name = "_ZNK5realm14ArrayTimestamp7get_anyEm"]
///
/// # Safety
/// `ret` is storage for a `Mixed`. `this` points to an initialized accessor of this class (a thunk: the base subobject it adjusts from); `ndx` is less than its size.
pub unsafe extern "C-unwind" fn timestamp_get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = int_null_get(this.add(L::ArrayTimestamp_m_seconds), ndx);
        if s.engaged as u8 == 0 {
            st(ret, 0, 0u32);
            return ret;
        }
        let ns = ArrayPtr(this.add(L::ArrayTimestamp_m_nanoseconds)).get(ndx);
        st(ret, 8, s.value);
        // Timestamp{m_seconds, m_nanoseconds, m_is_null = false}
        st(ret, 16, ns as u32);
        st(ret, 20, 0u8);
        st(ret, 0, M_TIMESTAMP);
        ret
    }
}

/// `Decimal128 ArrayDecimal128::get(size_t) const`
#[export_name = "_ZNK5realm15ArrayDecimal1283getEm"]
///
/// # Safety
/// `this` points to an initialized `ArrayDecimal128`; `ndx` is less than its size.
pub unsafe extern "C-unwind" fn decimal_get(this: *mut u8, ndx: usize) -> Decimal128 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::array_decimal128::get(this, ndx)
    }
}
