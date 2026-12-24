//! Port of `upstream/src/realm/array_decimal128.cpp`.
//!
//! `ArrayDecimal128` is the leaf for Decimal128 columns. It stores every element
//! at one of four widths — 0, 4, 8 or 16 bytes (BID32 / BID64 / BID128) — chosen
//! by `min_width` from the value's coefficient and exponent, and widens the whole
//! leaf when a value needs more. That width choice and the in-place re-encoding
//! in `upgrade_leaf` are on disk, which is what `rich_types.trace` checks.
//!
//! ## Object layout (measured, see abi/layout.rs)
//!
//! `class ArrayDecimal128 : public ArrayPayload, private Array` — 120 bytes:
//!
//! | offset | what |
//! |---|---|
//! | 0   | `ArrayPayload` vptr (primary) |
//! | 8   | `Array` subobject (its `Node` vptr at 8, `m_data` at 16, ...) |
//! | 64  | `ArrayParent` vptr inside `Array` (Array+56) |
//!
//! The object file also defined the class's vtable, typeinfo and typeinfo name
//! (key function `get_any`), the destructors and five thunks, and the
//! otherwise-inline `init_from_ref` it emitted for the vtable. All of them are
//! sole definitions, so all of them are defined here, or ld would extract the
//! C++ object to satisfy the first one missing.
//!
//! ## Exceptions
//!
//! `Node::alloc` / `do_copy_on_write` can throw (allocation failure, file size
//! limit). The calls are `C-unwind`, but this crate is built `panic = "abort"`,
//! so a C++ exception reaching a Rust frame aborts the process instead of
//! propagating. No trace reaches those throws. Recorded in JOURNAL.

use crate::abi::array::{memmove, ArrayPtr};
use crate::abi::decimal::{bid32_eq, Decimal128};
use crate::abi::layout as L;

const ARRAY_BASE: usize = L::ArrayDecimal128_ARRAY_BASE;
const _: () = assert!(ARRAY_BASE == 8);
const _: () = assert!(L::ArrayDecimal128_SIZE == 120);
/// Offset of the `ArrayParent` subobject from the start of `ArrayDecimal128`.
const PARENT_BASE: usize = ARRAY_BASE + L::Array_ARRAYPARENT_BASE;
const _: () = assert!(PARENT_BASE == 64);

#[inline]
unsafe fn arr(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(ARRAY_BASE))
}

/// `realm::npos`
const NPOS: usize = usize::MAX;

// ---------------------------------------------------------------------------
// The width decision. Mirrors the anonymous-namespace `min_width` exactly.
// ---------------------------------------------------------------------------

fn min_width(value: &Decimal128, zero_width_is_zero: bool) -> u8 {
    if value.is_null() {
        return if zero_width_is_zero { 4 } else { 0 };
    }

    let (coefficient, exponent, _sign) = value.unpack();
    if coefficient.w[1] == 0 {
        if coefficient.w[0] == 0 && exponent == 0 {
            return if zero_width_is_zero { 0 } else { 4 };
        }
        if coefficient.w[0] < (1u64 << 23) && exponent > -91 && exponent < 91 {
            return 4;
        }
        if coefficient.w[0] < (1u64 << 53) && exponent > -370 && exponent < 370 {
            return 8;
        }
    }
    16
}

// ---------------------------------------------------------------------------
// Header-inline accessors used by the out-of-line methods.
// ---------------------------------------------------------------------------

/// `ArrayDecimal128::get(size_t) const` (inline in the header).
pub(crate) unsafe fn get(this: *mut u8, ndx: usize) -> Decimal128 {
    let a = arr(this);
    match a.width() {
        0 => {
            if a.get_context_flag() {
                Decimal128::new()
            } else {
                Decimal128::null()
            }
        }
        4 => Decimal128::from_bid32(a.data().cast::<u32>().add(ndx).read_unaligned()),
        8 => Decimal128::from_bid64(a.data().cast::<u64>().add(ndx).read_unaligned()),
        16 => a.data().cast::<Decimal128>().add(ndx).read_unaligned(),
        _ => Decimal128::new(), // `return {};` (the default constructor)
    }
}

/// `void add(Decimal128 value) { insert(size(), value); }`
unsafe fn add(this: *mut u8, value: Decimal128) {
    let sz = arr(this).size();
    insert(this, sz, value);
}

// ---------------------------------------------------------------------------
// Exported methods
// ---------------------------------------------------------------------------

/// `void ArrayDecimal128::set(size_t ndx, Decimal128 value)`
#[export_name = "_ZN5realm15ArrayDecimal1283setEmNS_10Decimal128E"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: Decimal128) {
    let a = arr(this);
    a.copy_on_write();
    // m_data may move in upgrade_leaf; read it after.
    match upgrade_leaf(this, min_width(&value, a.get_context_flag()).into()) {
        0 => {}
        4 => {
            let v = value.to_bid32_unchecked();
            a.data().cast::<u32>().add(ndx).write_unaligned(v);
        }
        8 => {
            let v = value.to_bid64_unchecked();
            a.data().cast::<u64>().add(ndx).write_unaligned(v);
        }
        16 => {
            a.data().cast::<Decimal128>().add(ndx).write_unaligned(value);
        }
        _ => {}
    }
}

/// `void ArrayDecimal128::insert(size_t ndx, Decimal128 value)`
#[export_name = "_ZN5realm15ArrayDecimal1286insertEmNS_10Decimal128E"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: Decimal128) {
    let a = arr(this);
    if a.size() == 0 && value.cxx_eq(&Decimal128::new()) {
        // zero width should be interpreted as 0
        a.copy_on_write();
        a.set_context_flag(true);
    }
    // Allocate room for the new value
    match upgrade_leaf(this, min_width(&value, a.get_context_flag()).into()) {
        0 => {
            a.set_size_field(a.size() + 1);
            a.copy_on_write();
            a.set_header_size(a.size());
        }
        4 => {
            a.alloc(a.size() + 1, 4); // Throws
            let src = a.data().cast::<u32>().add(ndx);
            let dst = src.add(1);
            // Make gap for new value
            memmove(dst.cast(), src.cast(), 4 * (a.size() - 1 - ndx));
            src.write_unaligned(value.to_bid32_unchecked());
        }
        8 => {
            a.alloc(a.size() + 1, 8); // Throws
            let src = a.data().cast::<u64>().add(ndx);
            let dst = src.add(1);
            memmove(dst.cast(), src.cast(), 8 * (a.size() - 1 - ndx));
            src.write_unaligned(value.to_bid64_unchecked());
        }
        16 => {
            a.alloc(a.size() + 1, core::mem::size_of::<Decimal128>()); // Throws
            let src = a.data().cast::<Decimal128>().add(ndx);
            let dst = src.add(1);
            memmove(dst.cast(), src.cast(), 16 * (a.size() - 1 - ndx));
            src.write_unaligned(value);
        }
        _ => {}
    }
}

/// `void ArrayDecimal128::erase(size_t ndx)`
#[export_name = "_ZN5realm15ArrayDecimal1285eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let a = arr(this);
    a.copy_on_write();

    let w = a.width() as usize;
    if w != 0 {
        let dst = a.data().add(ndx * w);
        // Mirrors upstream: moves (m_size - ndx) elements, i.e. one element past
        // the last live one. That element is within capacity and is discarded by
        // the size update below; reproduced rather than "fixed".
        memmove(dst, dst.add(w), w * (a.size() - ndx));
    }

    // Update size (also in header)
    a.set_size_field(a.size() - 1);
    a.set_header_size(a.size());
}

/// `void ArrayDecimal128::move(ArrayDecimal128& dst_arr, size_t ndx)`
#[export_name = "_ZN5realm15ArrayDecimal1284moveERS0_m"]
pub unsafe extern "C-unwind" fn move_(this: *mut u8, dst_arr: *mut u8, ndx: usize) {
    let a = arr(this);
    let d = arr(dst_arr);
    let elements_to_move = a.size() - ndx;
    if elements_to_move != 0 {
        let w = a.width();
        if w >= d.width() {
            upgrade_leaf(dst_arr, w.into());
            let old_dst_size = d.size();
            d.alloc(old_dst_size + elements_to_move, w as usize);
            let dst = d.data().add(old_dst_size * w as usize);
            let src = a.data().add(ndx * w as usize);
            memmove(dst, src, elements_to_move * w as usize);
        } else {
            for i in 0..elements_to_move {
                add(dst_arr, get(this, ndx + i));
            }
        }
    }
    a.truncate(ndx);
}

/// `size_t ArrayDecimal128::find_first(Decimal128, size_t, size_t) const noexcept`
#[export_name = "_ZNK5realm15ArrayDecimal12810find_firstENS_10Decimal128Emm"]
pub unsafe extern "C" fn find_first(this: *mut u8, value: Decimal128, start: usize, mut end: usize) -> usize {
    let a = arr(this);
    let sz = a.size();
    if end == usize::MAX {
        end = sz;
    }

    let zero_width_is_zero = a.get_context_flag();
    let width = min_width(&value, zero_width_is_zero);
    match a.width() {
        0 => {
            if zero_width_is_zero {
                if value.cxx_eq(&Decimal128::new()) {
                    return 0;
                }
            } else if value.is_null() {
                return 0;
            }
        }
        4 => {
            if width <= 4 {
                let val32 = value.to_bid32_unchecked();
                let values = a.data().cast::<u32>();
                for i in start..end {
                    if bid32_eq(values.add(i).read_unaligned(), val32) {
                        return i;
                    }
                }
            }
        }
        8 => {
            if width <= 8 {
                let values = a.data().cast::<u64>();
                for i in start..end {
                    if Decimal128::from_bid64(values.add(i).read_unaligned()).cxx_eq(&value) {
                        return i;
                    }
                }
            }
        }
        16 => {
            let values = a.data().cast::<Decimal128>();
            for i in start..end {
                if values.add(i).read_unaligned().cxx_eq(&value) {
                    return i;
                }
            }
        }
        _ => {}
    }

    NPOS
}

/// `Mixed ArrayDecimal128::get_any(size_t) const` — returns a 24-byte `Mixed`
/// through the hidden sret pointer, which comes before `this`.
#[export_name = "_ZNK5realm15ArrayDecimal1287get_anyEm"]
pub unsafe extern "C" fn get_any(ret: *mut u8, this: *mut u8, ndx: usize) -> *mut u8 {
    let v = get(this, ndx);
    // inline Mixed::Mixed(Decimal128): only m_type, and the value when non-null,
    // are written. The rest of the Mixed is left as the caller's storage had it.
    if !v.is_null() {
        ret.add(L::Mixed_m_type).cast::<u32>().write(L::Mixed_TYPE_DECIMAL + 1);
        ret.add(L::Mixed_decimal_val).cast::<Decimal128>().write_unaligned(v);
    } else {
        ret.add(L::Mixed_m_type).cast::<u32>().write(0);
    }
    ret
}

/// `size_t ArrayDecimal128::upgrade_leaf(uint8_t width)` (protected)
#[export_name = "_ZN5realm15ArrayDecimal12812upgrade_leafEh"]
pub unsafe extern "C-unwind" fn upgrade_leaf(this: *mut u8, width: u32) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let width: u8 = width as u8;
    let a = arr(this);
    let m_width = a.width();
    if m_width == 16 {
        return 16;
    }
    if width <= m_width {
        return m_width as usize;
    }

    let m_size = a.size();
    if m_size == 0 {
        a.alloc(m_size, width as usize);
        return width as usize;
    }

    if m_width == 8 {
        // Upgrade to 16 bytes
        a.alloc(m_size, 16);
        let src = a.data().cast::<u64>();
        let dst = a.data().cast::<Decimal128>();
        // Back to front: the 16-byte slots overlap the 8-byte ones.
        let mut i = m_size;
        while i > 0 {
            let val = Decimal128::from_bid64(src.add(i - 1).read_unaligned());
            dst.add(i - 1).write_unaligned(val.raw());
            i -= 1;
        }
        return 16;
    }

    if m_width == 4 {
        a.alloc(m_size, width as usize);
        let src = a.data().cast::<u32>();
        if width == 8 {
            // Upgrade to 8 bytes
            let dst = a.data().cast::<u64>();
            let mut i = m_size;
            while i > 0 {
                let val = Decimal128::from_bid32(src.add(i - 1).read_unaligned());
                dst.add(i - 1).write_unaligned(val.to_bid64_unchecked());
                i -= 1;
            }
        } else if width == 16 {
            // Upgrade to 16 bytes
            let dst = a.data().cast::<Decimal128>();
            let mut i = m_size;
            while i > 0 {
                let val = Decimal128::from_bid32(src.add(i - 1).read_unaligned());
                dst.add(i - 1).write_unaligned(val.raw());
                i -= 1;
            }
        }
        return width as usize;
    }

    // Upgrade from zero width. Fill with either 0 or null.
    let fill_value = if a.get_context_flag() {
        Decimal128::from_int(0)
    } else {
        Decimal128::null()
    };

    if width == 4 {
        a.alloc(m_size, 4);
        let values = a.data().cast::<u32>();
        let fill = fill_value.to_bid32_unchecked();
        for i in 0..m_size {
            values.add(i).write_unaligned(fill);
        }
        return 4;
    } else if width == 8 {
        a.alloc(m_size, 8);
        let values = a.data().cast::<u64>();
        let fill = fill_value.to_bid64_unchecked();
        for i in 0..m_size {
            values.add(i).write_unaligned(fill);
        }
        return 8;
    }

    a.alloc(m_size, 16);
    let values = a.data().cast::<Decimal128>();
    for i in 0..m_size {
        values.add(i).write_unaligned(fill_value);
    }
    16
}

/// `void ArrayDecimal128::init_from_ref(ref_type) noexcept override` — inline in
/// the header, but the vtable needs an out-of-line copy and this TU emitted the
/// only one.
#[export_name = "_ZN5realm15ArrayDecimal12813init_from_refEm"]
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    arr(this).init_from_ref(r#ref);
}

// ---------------------------------------------------------------------------
// Destructors and thunks. Mirrors what GCC emitted (read from the oracle's
// object): the implicit destructor stores the primary vptr and tail-calls
// ~ArrayPayload; ~Array and ~Node are trivial and inlined away. The deleting
// destructor then frees sizeof(ArrayDecimal128) = 0x78 bytes.
// ---------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZN5realm12ArrayPayloadD2Ev"]
    fn array_payload_d2(this: *mut u8);
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, size: usize);
}

#[export_name = "_ZN5realm15ArrayDecimal128D2Ev"]
pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
    this.cast::<*const u8>().write(vtable_address_point());
    array_payload_d2(this);
}

#[export_name = "_ZN5realm15ArrayDecimal128D1Ev"]
pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
    dtor_d2(this);
}

#[export_name = "_ZN5realm15ArrayDecimal128D0Ev"]
pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
    dtor_d1(this);
    operator_delete_sized(this, L::ArrayDecimal128_SIZE);
}

#[export_name = "_ZThn8_N5realm15ArrayDecimal128D1Ev"]
pub unsafe extern "C" fn thunk8_d1(this: *mut u8) {
    dtor_d1(this.sub(ARRAY_BASE));
}
#[export_name = "_ZThn8_N5realm15ArrayDecimal128D0Ev"]
pub unsafe extern "C" fn thunk8_d0(this: *mut u8) {
    dtor_d0(this.sub(ARRAY_BASE));
}
#[export_name = "_ZThn64_N5realm15ArrayDecimal128D1Ev"]
pub unsafe extern "C" fn thunk64_d1(this: *mut u8) {
    dtor_d1(this.sub(PARENT_BASE));
}
#[export_name = "_ZThn64_N5realm15ArrayDecimal128D0Ev"]
pub unsafe extern "C" fn thunk64_d0(this: *mut u8) {
    dtor_d0(this.sub(PARENT_BASE));
}

// ---------------------------------------------------------------------------
// vtable, typeinfo, typeinfo name — laid out slot for slot as GCC emitted them
// (objdump -r of .data.rel.ro._ZTVN5realm15ArrayDecimal128E in the oracle).
// ---------------------------------------------------------------------------

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

/// A function symbol whose address goes in a table. Declared with no signature:
/// only the address is used.
macro_rules! fn_sym {
    ($($rust:ident = $sym:literal;)*) => {
        extern "C" { $( #[link_name = $sym] fn $rust(); )* }
    };
}
fn_sym! {
    set_parent_ = "_ZN5realm15ArrayDecimal12810set_parentEPNS_11ArrayParentEm";
    need_spec_ = "_ZNK5realm12ArrayPayload9need_specEv";
    set_spec_ = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm";
    calc_byte_len_ = "_ZNK5realm15ArrayDecimal12813calc_byte_lenEmm";
    thunk8_calc_byte_len_ = "_ZThn8_NK5realm15ArrayDecimal12813calc_byte_lenEmm";
    node_calc_item_count_ = "_ZNK5realm4Node15calc_item_countEmm";
    array_update_child_ref_ = "_ZN5realm5Array16update_child_refEmm";
    array_get_child_ref_ = "_ZNK5realm5Array13get_child_refEm";
    thunk56_get_child_ref_ = "_ZThn56_NK5realm5Array13get_child_refEm";
    thunk56_update_child_ref_ = "_ZThn56_N5realm5Array16update_child_refEmm";
}

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
    static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm12ArrayPayloadE"]
    static TYPEINFO_ARRAY_PAYLOAD: u8;
    #[link_name = "_ZTIN5realm5ArrayE"]
    static TYPEINFO_ARRAY: u8;
}

const fn fp(f: unsafe extern "C" fn()) -> Slot {
    Slot(f as *const u8)
}
const fn word(v: i64) -> Slot {
    Slot(v as usize as *const u8)
}

#[export_name = "_ZTSN5realm15ArrayDecimal128E"]
pub static TYPEINFO_NAME: [u8; 26] = *b"N5realm15ArrayDecimal128E\0";

/// `__vmi_class_type_info`: vptr, name, flags:u32, base_count:u32, then
/// {base typeinfo*, offset_flags} per base. ArrayPayload: public, offset 0
/// (`0x2`). Array: private, offset 8 (`8 << 8`).
#[export_name = "_ZTIN5realm15ArrayDecimal128E"]
pub static TYPEINFO: [Slot; 7] = [
    Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TYPEINFO_NAME.as_ptr()),
    word(2 << 32), // flags = 0, base_count = 2 (little-endian u32 pair)
    Slot(&raw const TYPEINFO_ARRAY_PAYLOAD),
    word(0x2),
    Slot(&raw const TYPEINFO_ARRAY),
    word((ARRAY_BASE as i64) << 8),
];

#[export_name = "_ZTVN5realm15ArrayDecimal128E"]
pub static VTABLE: [Slot; 24] = [
    // primary: ArrayDecimal128 / ArrayPayload
    word(0),
    Slot(TYPEINFO.as_ptr().cast()),
    Slot(dtor_d1 as *const u8),
    Slot(dtor_d0 as *const u8),
    Slot(init_from_ref as *const u8),
    fp(set_parent_),
    Slot(get_any as *const u8),
    fp(need_spec_),
    fp(set_spec_),
    fp(calc_byte_len_),
    // secondary: Array-in-ArrayDecimal128 (offset 8)
    word(-(ARRAY_BASE as i64)),
    Slot(TYPEINFO.as_ptr().cast()),
    Slot(thunk8_d1 as *const u8),
    Slot(thunk8_d0 as *const u8),
    fp(thunk8_calc_byte_len_),
    fp(node_calc_item_count_),
    fp(array_update_child_ref_),
    fp(array_get_child_ref_),
    // secondary: ArrayParent-in-Array-in-ArrayDecimal128 (offset 64)
    word(-(PARENT_BASE as i64)),
    Slot(TYPEINFO.as_ptr().cast()),
    Slot(thunk64_d1 as *const u8),
    Slot(thunk64_d0 as *const u8),
    fp(thunk56_get_child_ref_),
    fp(thunk56_update_child_ref_),
];

/// `vtable for ArrayDecimal128 + 16`, the primary address point.
#[inline]
fn vtable_address_point() -> *const u8 {
    VTABLE.as_ptr().cast::<u8>().wrapping_add(16)
}

// Section sizes in the oracle object: vtable 0xc0, typeinfo 0x38, name 0x1a.
const _: () = assert!(core::mem::size_of::<[Slot; 24]>() == 0xc0);
const _: () = assert!(core::mem::size_of::<[Slot; 7]>() == 0x38);
const _: () = assert!(core::mem::size_of::<[u8; 26]>() == 0x1a);
