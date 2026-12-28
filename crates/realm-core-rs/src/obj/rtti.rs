//! Vtables and RTTI obj.cpp defines.
//!
//! * `BasicArrayNull<float>` / `BasicArrayNull<double>`: their first archive
//!   definers are cluster.o and obj.o, both ported, so the vtables, type info,
//!   destructors and the `get_any` override (with their `this`-adjusting
//!   thunks) are defined here. Their `BasicArray<T>` members come from query.o.

use super::get::{mixed_double, mixed_float};
use super::*;
use crate::basic_array::BasicArray;
use crate::bpt::export;
use crate::query::arrays::{
    need_spec as array_payload_need_spec, set_spec as array_payload_set_spec,
};

pub use crate::abi::vtable::Slot;

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm10BasicArrayIfEE"]
    static BASIC_ARRAY_F_TI: [*const u8; 0];
    #[link_name = "_ZTIN5realm10BasicArrayIdEE"]
    static BASIC_ARRAY_D_TI: [*const u8; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIfEE"]
    static BASIC_ARRAY_F_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIdEE"]
    static BASIC_ARRAY_D_VTABLE: [*const u8; 0];

    #[link_name = "_ZNK5realm10BasicArrayIfE13calc_byte_lenEmm"]
    fn ba_f_calc_byte_len();
    #[link_name = "_ZNK5realm10BasicArrayIfE15calc_item_countEmm"]
    fn ba_f_calc_item_count();
    #[link_name = "_ZN5realm10BasicArrayIfE13init_from_refEm"]
    fn ba_f_init_from_ref();
    #[link_name = "_ZN5realm10BasicArrayIfE10set_parentEPNS_11ArrayParentEm"]
    fn ba_f_set_parent();
    #[link_name = "_ZThn56_N5realm10BasicArrayIfE13init_from_refEm"]
    fn ba_f_thn_init_from_ref();
    #[link_name = "_ZThn56_N5realm10BasicArrayIfE10set_parentEPNS_11ArrayParentEm"]
    fn ba_f_thn_set_parent();
    #[link_name = "_ZNK5realm10BasicArrayIdE13calc_byte_lenEmm"]
    fn ba_d_calc_byte_len();
    #[link_name = "_ZNK5realm10BasicArrayIdE15calc_item_countEmm"]
    fn ba_d_calc_item_count();
    #[link_name = "_ZN5realm10BasicArrayIdE13init_from_refEm"]
    fn ba_d_init_from_ref();
    #[link_name = "_ZN5realm10BasicArrayIdE10set_parentEPNS_11ArrayParentEm"]
    fn ba_d_set_parent();
    #[link_name = "_ZThn56_N5realm10BasicArrayIdE13init_from_refEm"]
    fn ba_d_thn_init_from_ref();
    #[link_name = "_ZThn56_N5realm10BasicArrayIdE10set_parentEPNS_11ArrayParentEm"]
    fn ba_d_thn_set_parent();
}

// ---------------------------------------------------------------------------
// BasicArrayNull<T>
// ---------------------------------------------------------------------------

/// The `ArrayPayload` base sits at +56, after the `Node`.
const PAYLOAD: usize = 0x38;
const _: () = assert!(PAYLOAD == L::Node_SIZE);

#[export_name = "_ZTSN5realm14BasicArrayNullIfEE"]
pub static BAN_F_TS: [u8; 28] = *b"N5realm14BasicArrayNullIfEE\0";
#[export_name = "_ZTSN5realm14BasicArrayNullIdEE"]
pub static BAN_D_TS: [u8; 28] = *b"N5realm14BasicArrayNullIdEE\0";

#[export_name = "_ZTIN5realm14BasicArrayNullIfEE"]
pub static BAN_F_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(BAN_F_TS.as_ptr()),
    Slot((&raw const BASIC_ARRAY_F_TI).cast()),
];
#[export_name = "_ZTIN5realm14BasicArrayNullIdEE"]
pub static BAN_D_TI: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(BAN_D_TS.as_ptr()),
    Slot((&raw const BASIC_ARRAY_D_TI).cast()),
];

#[export_name = "_ZTVN5realm14BasicArrayNullIfEE"]
pub static BAN_F_VTABLE: [Slot; 18] = [
    Slot(core::ptr::null()),
    Slot(BAN_F_TI.as_ptr().cast()),
    Slot(ban_f_d1 as *const u8),
    Slot(ban_f_d0 as *const u8),
    Slot(ba_f_calc_byte_len as *const u8),
    Slot(ba_f_calc_item_count as *const u8),
    Slot(ba_f_init_from_ref as *const u8),
    Slot(ba_f_set_parent as *const u8),
    Slot(ban_f_get_any as *const u8),
    Slot((-(PAYLOAD as isize)) as *const u8),
    Slot(BAN_F_TI.as_ptr().cast()),
    Slot(ban_f_thn_d1 as *const u8),
    Slot(ban_f_thn_d0 as *const u8),
    Slot(ba_f_thn_init_from_ref as *const u8),
    Slot(ba_f_thn_set_parent as *const u8),
    Slot(ban_f_thn_get_any as *const u8),
    Slot(array_payload_need_spec as *const u8),
    Slot(array_payload_set_spec as *const u8),
];
#[export_name = "_ZTVN5realm14BasicArrayNullIdEE"]
pub static BAN_D_VTABLE: [Slot; 18] = [
    Slot(core::ptr::null()),
    Slot(BAN_D_TI.as_ptr().cast()),
    Slot(ban_d_d1 as *const u8),
    Slot(ban_d_d0 as *const u8),
    Slot(ba_d_calc_byte_len as *const u8),
    Slot(ba_d_calc_item_count as *const u8),
    Slot(ba_d_init_from_ref as *const u8),
    Slot(ba_d_set_parent as *const u8),
    Slot(ban_d_get_any as *const u8),
    Slot((-(PAYLOAD as isize)) as *const u8),
    Slot(BAN_D_TI.as_ptr().cast()),
    Slot(ban_d_thn_d1 as *const u8),
    Slot(ban_d_thn_d0 as *const u8),
    Slot(ba_d_thn_init_from_ref as *const u8),
    Slot(ba_d_thn_set_parent as *const u8),
    Slot(ban_d_thn_get_any as *const u8),
    Slot(array_payload_need_spec as *const u8),
    Slot(array_payload_set_spec as *const u8),
];

/// `~BasicArrayNull()`: sets the vptrs of `BasicArray<T>`, then destroys the `ArrayPayload`.
///
/// # Safety
/// `this` must be a constructed array that is not used again, and `vtable` that of its `BasicArray<T>`.
unsafe fn destroy(this: *mut u8, vtable: *const [*const u8; 0]) {
    let vtable = vtable.cast::<u8>();
    // SAFETY: same contract. The vtable has these two address points.
    unsafe {
        this.cast::<*const u8>().write(vtable.add(0x10));
        this.add(PAYLOAD).cast::<*const u8>().write(vtable.add(0x58));
        crate::node::array_payload_d2(this.add(PAYLOAD));
    }
}

/// The members of `BasicArrayNull<$T>`. The thunks get a pointer to the `ArrayPayload`.
macro_rules! members {
    ($T:ty, $vtable:ident, $mixed:expr, [$($sym:literal),*], $d1:ident, $d0:ident, $get_any:ident,
     $thunk_d1:ident, $thunk_d0:ident, $thunk_get_any:ident) => {
        members!(@define $T, $vtable, $mixed, $($sym),*, $d1, $d0, $get_any, $thunk_d1, $thunk_d0, $thunk_get_any);
    };
    (@define $T:ty, $vtable:ident, $mixed:expr, $sd2:literal, $sd1:literal, $sd0:literal, $sget:literal,
     $std1:literal, $std0:literal, $stget:literal, $d1:ident, $d0:ident, $get_any:ident,
     $thunk_d1:ident, $thunk_d0:ident, $thunk_get_any:ident) => {
        export!($sd2, unsafe noexcept fn(this: *mut u8) {
            // SAFETY: C++ destroys the array once.
            unsafe { destroy(this, &raw const $vtable) }
        });
        /// # Safety
        /// `this` must be a constructed array that is not used again.
        #[export_name = $sd1]
        unsafe extern "C" fn $d1(this: *mut u8) {
            // SAFETY: same contract.
            unsafe { destroy(this, &raw const $vtable) }
        }
        /// # Safety
        /// `this` must be a constructed array from `operator new` that is not used again.
        #[export_name = $sd0]
        unsafe extern "C" fn $d0(this: *mut u8) {
            // SAFETY: same contract.
            unsafe {
                destroy(this, &raw const $vtable);
                crate::cxx::operator_delete(this, 0x40);
            }
        }
        /// `Mixed get_any(size_t ndx) const`
        ///
        /// # Safety
        /// `this` must be an attached array that has the element.
        #[export_name = $sget]
        unsafe extern "C" fn $get_any(this: *mut u8, ndx: usize) -> Mixed {
            // SAFETY: same contract.
            $mixed(unsafe { BasicArray::<$T>::from_ptr(this) }.get_nullable(ndx))
        }
        /// # Safety
        /// `payload` must be in an array as the destructor takes.
        #[export_name = $std1]
        unsafe extern "C" fn $thunk_d1(payload: *mut u8) {
            // SAFETY: same contract.
            unsafe { $d1(payload.sub(PAYLOAD)) }
        }
        /// # Safety
        /// `payload` must be in an array as the destructor takes.
        #[export_name = $std0]
        unsafe extern "C" fn $thunk_d0(payload: *mut u8) {
            // SAFETY: same contract.
            unsafe { $d0(payload.sub(PAYLOAD)) }
        }
        /// # Safety
        /// `payload` must be in an array that has the element.
        #[export_name = $stget]
        unsafe extern "C" fn $thunk_get_any(payload: *mut u8, ndx: usize) -> Mixed {
            // SAFETY: same contract.
            unsafe { $get_any(payload.sub(PAYLOAD), ndx) }
        }
    };
}
members!(
    f32,
    BASIC_ARRAY_F_VTABLE,
    mixed_float,
    [
        "_ZN5realm14BasicArrayNullIfED2Ev",
        "_ZN5realm14BasicArrayNullIfED1Ev",
        "_ZN5realm14BasicArrayNullIfED0Ev",
        "_ZNK5realm14BasicArrayNullIfE7get_anyEm",
        "_ZThn56_N5realm14BasicArrayNullIfED1Ev",
        "_ZThn56_N5realm14BasicArrayNullIfED0Ev",
        "_ZThn56_NK5realm14BasicArrayNullIfE7get_anyEm"
    ],
    ban_f_d1,
    ban_f_d0,
    ban_f_get_any,
    ban_f_thn_d1,
    ban_f_thn_d0,
    ban_f_thn_get_any
);
members!(
    f64,
    BASIC_ARRAY_D_VTABLE,
    mixed_double,
    [
        "_ZN5realm14BasicArrayNullIdED2Ev",
        "_ZN5realm14BasicArrayNullIdED1Ev",
        "_ZN5realm14BasicArrayNullIdED0Ev",
        "_ZNK5realm14BasicArrayNullIdE7get_anyEm",
        "_ZThn56_N5realm14BasicArrayNullIdED1Ev",
        "_ZThn56_N5realm14BasicArrayNullIdED0Ev",
        "_ZThn56_NK5realm14BasicArrayNullIdE7get_anyEm"
    ],
    ban_d_d1,
    ban_d_d0,
    ban_d_get_any,
    ban_d_thn_d1,
    ban_d_thn_d0,
    ban_d_thn_get_any
);

// `ObjCollectionBase<LstBase>::~ObjCollectionBase()` (D2/D1). obj.cpp.o was
// the last C++ definer the unwind probe extracted; every other definer is a
// ported .o, so the Rust stack must define it strongly. Mirrors the oracle
// body: reset both vptrs, free the ObjList key vector, run ~ObjList, reset the
// primary vptr to CollectionBase's and tail-call ~Collection.
core::arch::global_asm!(
    ".pushsection .text.realm_rs_ocb_lst_d2,\"ax\",@progbits",
    ".hidden _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev",
    ".globl _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev",
    ".type _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev,@function",
    "_ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev:",
    "    .cfi_startproc",
    "    pushq %rbx",
    "    .cfi_def_cfa_offset 16",
    "    .cfi_offset %rbx, -16",
    "    movq %rdi, %rbx",
    "    leaq _ZTVN5realm17ObjCollectionBaseINS_7LstBaseEEE+0x10(%rip), %rax",
    "    movq %rax, (%rdi)",
    "    leaq _ZTVN5realm17ObjCollectionBaseINS_7LstBaseEEE+0x1c0(%rip), %rax",
    "    movq %rax, 8(%rdi)",
    "    movq 0x10(%rdi), %rdi",
    "    testq %rdi, %rdi",
    "    je 1f",
    "    movq 0x20(%rbx), %rsi",
    "    subq %rdi, %rsi",
    "    call _ZdlPvm@PLT",
    "1:",
    "    leaq 8(%rbx), %rdi",
    "    call _ZN5realm7ObjListD2Ev@PLT",
    "    leaq _ZTVN5realm14CollectionBaseE+0x10(%rip), %rax",
    "    movq %rax, (%rbx)",
    "    movq %rbx, %rdi",
    "    popq %rbx",
    "    .cfi_def_cfa_offset 8",
    "    jmp _ZN5realm10CollectionD2Ev@PLT",
    "    .cfi_endproc",
    ".size _ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev, .-_ZN5realm17ObjCollectionBaseINS_7LstBaseEED2Ev",
    ".popsection",
    options(att_syntax)
);
