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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::{ptr, slice};

use crate::abi::array::ArrayPtr;
use crate::abi::decimal::{bid32_eq, Decimal128};
use crate::abi::layout as L;
use crate::node::array_payload_d2;
use crate::types::Mixed;

const ARRAY_BASE: usize = L::ArrayDecimal128_ARRAY_BASE;
const _: () = assert!(ARRAY_BASE == 8);
const _: () = assert!(L::ArrayDecimal128_SIZE == 120);
/// Offset of the `ArrayParent` subobject from the start of `ArrayDecimal128`.
const PARENT_BASE: usize = ARRAY_BASE + L::Array_ARRAYPARENT_BASE;
const _: () = assert!(PARENT_BASE == 64);
const _: () = assert!(L::Mixed_decimal_val == 8);

/// `realm::npos`
const NPOS: usize = usize::MAX;

/// The width decision. Mirrors the anonymous-namespace `min_width` exactly.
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

/// The value in `bytes`, an element of 4, 8 or 16 bytes.
fn decode(bytes: &[u8]) -> Decimal128 {
    match *bytes {
        [a, b, c, d] => Decimal128::from_bid32(u32::from_le_bytes([a, b, c, d])),
        [a, b, c, d, e, f, g, h] => Decimal128::from_bid64(u64::from_le_bytes([a, b, c, d, e, f, g, h])),
        _ => match <[u8; 16]>::try_from(bytes) {
            Ok(bytes) => {
                let v = u128::from_le_bytes(bytes);
                Decimal128 { w: [v as u64, (v >> 64) as u64] }
            }
            Err(_) => Decimal128::new(), // `return {};` for any other width
        },
    }
}

/// Write `value` to `bytes`, an element of 4, 8 or 16 bytes. `value` must fit.
fn encode(value: &Decimal128, bytes: &mut [u8]) {
    match bytes.len() {
        4 => bytes.copy_from_slice(&value.to_bid32_unchecked().to_le_bytes()),
        8 => bytes.copy_from_slice(&value.to_bid64_unchecked().to_le_bytes()),
        16 => {
            bytes[..8].copy_from_slice(&value.w[0].to_le_bytes());
            bytes[8..].copy_from_slice(&value.w[1].to_le_bytes());
        }
        _ => {}
    }
}

/// The array of a C++ `ArrayDecimal128`. It is **attached** or **writable** when
/// its array is. The array's width is that of an element in bytes; at width 0,
/// every element is zero if the context flag is set, and null if not.
#[derive(Clone, Copy)]
struct Decimals(ArrayPtr);

impl Decimals {
    fn new(this: *mut u8) -> Self {
        Decimals(ArrayPtr(this.wrapping_add(ARRAY_BASE)))
    }

    /// # Safety
    /// Needs an attached leaf.
    unsafe fn width(self) -> usize {
        // SAFETY: same contract.
        unsafe { usize::from(self.0.width()) }
    }

    /// The bytes of elements `begin..end`.
    ///
    /// # Safety
    /// Needs an attached leaf with at least `end` elements, which must not change
    /// while the slice is in use.
    unsafe fn payload<'a>(self, begin: usize, end: usize) -> &'a [u8] {
        // SAFETY: the payload holds `size` elements of `width` bytes.
        unsafe {
            let width = self.width();
            slice::from_raw_parts(self.0.data().add(begin * width), (end - begin) * width)
        }
    }
}

/// `ArrayDecimal128::get(size_t) const` (inline in the header).
///
/// # Safety
/// `this` must be an attached `ArrayDecimal128` with more than `ndx` elements.
pub(crate) unsafe fn get(this: *mut u8, ndx: usize) -> Decimal128 {
    let leaf = Decimals::new(this);
    // SAFETY: nothing changes the leaf during the call.
    unsafe {
        if leaf.width() == 0 && !leaf.0.get_context_flag() {
            return Decimal128::null();
        }
        decode(leaf.payload(ndx, ndx + 1))
    }
}

// ---------------------------------------------------------------------------
// Exported methods
// ---------------------------------------------------------------------------

/// `void ArrayDecimal128::set(size_t ndx, Decimal128 value)`
///
/// # Safety
/// `this` must be an attached `ArrayDecimal128` with a valid or null parent and
/// more than `ndx` elements.
#[export_name = "_ZN5realm15ArrayDecimal1283setEmNS_10Decimal128E"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: Decimal128) {
    let a = Decimals::new(this).0;
    // SAFETY: `copy_on_write` and `upgrade_leaf` leave the leaf writable. The
    // payload is borrowed only after they return.
    unsafe {
        a.copy_on_write(); // Throws
        let width = upgrade_leaf(this, min_width(&value, a.get_context_flag()).into()); // Throws
        encode(&value, &mut a.payload_mut()[ndx * width..][..width]);
    }
}

/// `void ArrayDecimal128::insert(size_t ndx, Decimal128 value)`
///
/// # Safety
/// `this` must be an attached `ArrayDecimal128` with a valid or null parent and at
/// least `ndx` elements.
#[export_name = "_ZN5realm15ArrayDecimal1286insertEmNS_10Decimal128E"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: Decimal128) {
    let a = Decimals::new(this).0;
    // SAFETY: `copy_on_write` and `alloc` make the leaf writable, `alloc` with room
    // for one more element. The payload is borrowed only after they return.
    unsafe {
        let old_size = a.size();
        if old_size == 0 && value.cxx_eq(&Decimal128::new()) {
            // zero width should be interpreted as 0
            a.copy_on_write(); // Throws
            a.set_context_flag(true);
        }
        let width = upgrade_leaf(this, min_width(&value, a.get_context_flag()).into()); // Throws
        if width == 0 {
            a.set_size_field(old_size + 1);
            a.copy_on_write(); // Throws
            a.set_header_size(old_size + 1);
            return;
        }
        // Allocate room for the new value
        a.alloc(old_size + 1, width); // Throws
        let payload = a.payload_mut();
        // Make gap for new value
        payload.copy_within(ndx * width..old_size * width, (ndx + 1) * width);
        encode(&value, &mut payload[ndx * width..][..width]);
    }
}

/// `void ArrayDecimal128::erase(size_t ndx)`
///
/// # Safety
/// `this` must be an attached `ArrayDecimal128` with a valid or null parent and
/// more than `ndx` elements. The bytes of one element after the last one must be
/// readable; see below.
#[export_name = "_ZN5realm15ArrayDecimal1285eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let leaf = Decimals::new(this);
    let a = leaf.0;
    // SAFETY: `copy_on_write` makes the leaf writable. As in C++, `size - ndx`
    // elements move, one more than there are after `ndx`. Its bytes land in the slot
    // that becomes unused, which can be in the node's padding and so in the file. It
    // can lie after the node, so this is a raw copy and not one within a slice.
    unsafe {
        a.copy_on_write(); // Throws
        let (size, width) = (a.size(), leaf.width());
        let dst = a.data().add(ndx * width);
        ptr::copy(dst.add(width), dst, (size - ndx) * width);

        // Update size (also in header)
        a.set_size_field(size - 1);
        a.set_header_size(size - 1);
    }
}

/// `void ArrayDecimal128::move(ArrayDecimal128& dst_arr, size_t ndx)`
///
/// # Safety
/// `this` and `dst_arr` must be attached and different `ArrayDecimal128`s with valid
/// or null parents, and `this` must have at least `ndx` elements.
#[export_name = "_ZN5realm15ArrayDecimal1284moveERS0_m"]
pub unsafe extern "C-unwind" fn move_(this: *mut u8, dst_arr: *mut u8, ndx: usize) {
    let (src, dst) = (Decimals::new(this), Decimals::new(dst_arr));
    // SAFETY: the elements are copied before they are removed. The two leaves have
    // different nodes, and `dst`'s payload is borrowed only after `alloc` returns.
    unsafe {
        let (size, width) = (src.0.size(), src.width());
        if ndx < size {
            if width >= dst.width() {
                upgrade_leaf(dst_arr, width as u32); // Throws
                let old_size = dst.0.size();
                dst.0.alloc(old_size + size - ndx, width); // Throws
                let moved = src.payload(ndx, size);
                dst.0.payload_mut()[old_size * width..][..moved.len()].copy_from_slice(moved);
            } else {
                for i in ndx..size {
                    // `ArrayDecimal128::add(Decimal128)` (inline)
                    insert(dst_arr, dst.0.size(), get(this, i)); // Throws
                }
            }
        }
        src.0.truncate(ndx);
    }
}

/// `size_t ArrayDecimal128::find_first(Decimal128, size_t, size_t) const noexcept`
///
/// # Safety
/// `this` must be an attached `ArrayDecimal128`. `end` must be `usize::MAX` or at
/// most its size, and `start` at most `end`.
#[export_name = "_ZNK5realm15ArrayDecimal12810find_firstENS_10Decimal128Emm"]
pub unsafe extern "C" fn find_first(this: *mut u8, value: Decimal128, start: usize, end: usize) -> usize {
    let leaf = Decimals::new(this);
    // SAFETY: nothing changes the leaf during the call.
    let (width, zero_width_is_zero, payload) = unsafe {
        let end = if end == NPOS { leaf.0.size() } else { end };
        (leaf.width(), leaf.0.get_context_flag(), leaf.payload(start, end.max(start)))
    };
    if width == 0 {
        // As in C++, `start` is not looked at.
        let hit = if zero_width_is_zero { value.cxx_eq(&Decimal128::new()) } else { value.is_null() };
        return if hit { 0 } else { NPOS };
    }
    if usize::from(min_width(&value, zero_width_is_zero)) > width {
        return NPOS; // the value would have widened the leaf
    }
    let mut elements = payload.chunks_exact(width);
    let found = if width == 4 {
        let value = value.to_bid32_unchecked();
        elements.position(|e| e.try_into().is_ok_and(|e| bid32_eq(u32::from_le_bytes(e), value)))
    } else {
        elements.position(|e| decode(e).cxx_eq(&value))
    };
    found.map_or(NPOS, |i| start + i)
}

/// `Mixed ArrayDecimal128::get_any(size_t) const`: returns a 24-byte `Mixed`
/// through the hidden sret pointer, which comes before `this`. As in C++, a null
/// sets only the type, and the padding is never written.
///
/// # Safety
/// As for [`get`], and `ret` must be writable.
#[export_name = "_ZNK5realm15ArrayDecimal1287get_anyEm"]
pub unsafe extern "C" fn get_any(ret: *mut Mixed, this: *mut u8, ndx: usize) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe {
        let v = get(this, ndx);
        if v.is_null() {
            (*ret).m_type = 0;
        } else {
            (*ret).m_type = L::Mixed_TYPE_DECIMAL + 1;
            (*ret).w = v.w;
        }
    }
    ret
}

/// `size_t ArrayDecimal128::upgrade_leaf(uint8_t width)` (protected): widen the
/// elements to `width` bytes, if they are narrower, and return their width.
///
/// # Safety
/// `this` must be an attached `ArrayDecimal128` with a valid or null parent.
#[export_name = "_ZN5realm15ArrayDecimal12812upgrade_leafEh"]
pub unsafe extern "C-unwind" fn upgrade_leaf(this: *mut u8, width: u32) -> usize {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let new_width = usize::from(width as u8);
    let leaf = Decimals::new(this);
    // SAFETY: `alloc` makes the leaf writable with room for the wider elements. The
    // payload is borrowed only after it returns.
    unsafe {
        let old_width = leaf.width();
        if new_width <= old_width {
            return old_width;
        }
        let size = leaf.0.size();
        // What an element of width 0 stands for: either 0 or null.
        let fill = if leaf.0.get_context_flag() { Decimal128::from_int(0) } else { Decimal128::null() };
        // C++ goes from 8 to 16 whatever is asked for, but only 16 is more than 8.
        leaf.0.alloc(size, new_width); // Throws

        let payload = leaf.0.payload_mut();
        // Back to front: the wider elements overlap the narrower ones.
        for i in (0..size).rev() {
            let value = if old_width == 0 { fill } else { decode(&payload[i * old_width..][..old_width]) };
            encode(&value, &mut payload[i * new_width..][..new_width]);
        }
        new_width
    }
}

/// `void ArrayDecimal128::init_from_ref(ref_type) noexcept override`: inline in
/// the header, but the vtable needs an out-of-line copy and this TU emitted the
/// only one.
///
/// # Safety
/// `this` must be a constructed `ArrayDecimal128`, and `ref` a decimal leaf in its
/// allocator.
#[export_name = "_ZN5realm15ArrayDecimal12813init_from_refEm"]
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    // SAFETY: same contract.
    unsafe { Decimals::new(this).0.init_from_ref(r#ref) };
}

// ---------------------------------------------------------------------------
// Destructors and thunks. Mirrors what GCC emitted (read from the oracle's
// object): the implicit destructor stores the primary vptr and tail-calls
// ~ArrayPayload; ~Array and ~Node are trivial and inlined away. The deleting
// destructor then frees sizeof(ArrayDecimal128) = 0x78 bytes.
// ---------------------------------------------------------------------------

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, size: usize);
}

/// # Safety
/// `this` must be a constructed `ArrayDecimal128` that is not used again.
#[export_name = "_ZN5realm15ArrayDecimal128D2Ev"]
pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
    // SAFETY: the object starts with its vptr.
    unsafe { this.cast::<*const u8>().write(vtable_address_point()) };
    array_payload_d2(this);
}

/// # Safety
/// As for [`dtor_d2`].
#[export_name = "_ZN5realm15ArrayDecimal128D1Ev"]
pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { dtor_d2(this) };
}

/// # Safety
/// As for [`dtor_d2`], and `this` must come from `operator new`.
#[export_name = "_ZN5realm15ArrayDecimal128D0Ev"]
pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        dtor_d1(this);
        operator_delete_sized(this, L::ArrayDecimal128_SIZE);
    }
}

/// # Safety
/// As for [`dtor_d1`], with `this` at the `Array` subobject.
#[export_name = "_ZThn8_N5realm15ArrayDecimal128D1Ev"]
pub unsafe extern "C" fn thunk8_d1(this: *mut u8) {
    // SAFETY: the subobject is this far into the object.
    unsafe { dtor_d1(this.sub(ARRAY_BASE)) };
}
/// # Safety
/// As for [`dtor_d0`], with `this` at the `Array` subobject.
#[export_name = "_ZThn8_N5realm15ArrayDecimal128D0Ev"]
pub unsafe extern "C" fn thunk8_d0(this: *mut u8) {
    // SAFETY: the subobject is this far into the object.
    unsafe { dtor_d0(this.sub(ARRAY_BASE)) };
}
/// # Safety
/// As for [`dtor_d1`], with `this` at the `ArrayParent` subobject.
#[export_name = "_ZThn64_N5realm15ArrayDecimal128D1Ev"]
pub unsafe extern "C" fn thunk64_d1(this: *mut u8) {
    // SAFETY: the subobject is this far into the object.
    unsafe { dtor_d1(this.sub(PARENT_BASE)) };
}
/// # Safety
/// As for [`dtor_d0`], with `this` at the `ArrayParent` subobject.
#[export_name = "_ZThn64_N5realm15ArrayDecimal128D0Ev"]
pub unsafe extern "C" fn thunk64_d0(this: *mut u8) {
    // SAFETY: the subobject is this far into the object.
    unsafe { dtor_d0(this.sub(PARENT_BASE)) };
}

// ---------------------------------------------------------------------------
// vtable, typeinfo, typeinfo name — laid out slot for slot as GCC emitted them
// (objdump -r of .data.rel.ro._ZTVN5realm15ArrayDecimal128E in the oracle).
// ---------------------------------------------------------------------------

#[repr(transparent)]
pub struct Slot(*const u8);
// SAFETY: a slot is a constant that nothing writes to.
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
