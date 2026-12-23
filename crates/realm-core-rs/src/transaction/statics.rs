//! transaction.cpp's static state and its `UniqueFunction` lambda classes.
//!
//! `std::map<DB::TransactStage, const char*> log_stage` is built by
//! `_GLOBAL__sub_I_transaction.cpp` from an initializer list (three 0x30-byte
//! nodes, inserted in list order: frozen, write, read) and destroyed at exit
//! through `__cxa_atexit`. `init_statics` does the same and is run at the
//! oracle's place in the `.init_array` pass by `group.rs`'s early-init hook.

use super::{fld, vfn};
use crate::abi::layout as L;
use core::ptr::null_mut;

// --- log_stage -------------------------------------------------------------------

/// `std::map` header: compare (empty, padded), header node (color, parent,
/// left, right), node count. `_ZN5realm9log_stageE` is a hidden symbol in the
/// oracle; nothing outside transaction.o names it.
#[repr(C)]
struct StageMap {
    _cmp: u64,
    color: u32,
    _pad: u32,
    parent: *mut u8,
    left: *mut u8,
    right: *mut u8,
    count: usize,
}
const _: () = assert!(core::mem::size_of::<StageMap>() == L::StdMap_SIZE);

static mut LOG_STAGE: StageMap = StageMap {
    _cmp: 0,
    color: 0,
    _pad: 0,
    parent: null_mut(),
    left: null_mut(),
    right: null_mut(),
    count: 0,
};

/// `_Rb_tree_node<pair<const TransactStage, const char*>>`
const NODE_SIZE: usize = L::RbNode_value + 16;
const N_LEFT: usize = 16;
const N_RIGHT: usize = 24;
const N_KEY: usize = L::RbNode_value;
const N_VAL: usize = L::RbNode_value + 8;
const _: () = assert!(NODE_SIZE == 0x30 && N_KEY == 0x20);

extern "C" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, node: *mut u8, parent: *mut u8, header: *mut u8);
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), arg: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
    #[link_name = "_ZdlPvm"]
    fn operator_delete_sized(p: *mut u8, n: usize);
}

#[inline]
unsafe fn header() -> *mut u8 {
    (&raw mut LOG_STAGE.color).cast()
}

/// Insert a node for `key` (not present) with value `val`: the unique
/// position below the root, left of the parent if `key` sorts before it.
unsafe fn insert_new(key: i32, val: *const u8) -> *mut u8 {
    let hdr = header();
    let mut x = LOG_STAGE.parent;
    let mut parent = hdr;
    while !x.is_null() {
        parent = x;
        x = if key < *fld::<i32>(x, N_KEY) { *fld::<*mut u8>(x, N_LEFT) } else { *fld::<*mut u8>(x, N_RIGHT) };
    }
    let z = crate::cxx::operator_new(NODE_SIZE);
    *fld::<i32>(z, N_KEY) = key;
    *fld::<*const u8>(z, N_VAL) = val;
    let left = parent == hdr || key < *fld::<i32>(parent, N_KEY);
    rb_insert_and_rebalance(left, z, parent, hdr);
    LOG_STAGE.count += 1;
    z
}

/// `std::map::_M_erase(x)`: right subtree first, then walk left.
unsafe fn erase_subtree(mut x: *mut u8) {
    while !x.is_null() {
        erase_subtree(*fld::<*mut u8>(x, N_RIGHT));
        let y = *fld::<*mut u8>(x, N_LEFT);
        operator_delete_sized(x, NODE_SIZE);
        x = y;
    }
}

unsafe extern "C" fn log_stage_dtor(_p: *mut u8) {
    erase_subtree(LOG_STAGE.parent);
}

/// `_GLOBAL__sub_I_transaction.cpp`
pub(crate) unsafe fn init_statics() {
    let hdr = header();
    LOG_STAGE.color = 0;
    LOG_STAGE.parent = null_mut();
    LOG_STAGE.left = hdr;
    LOG_STAGE.right = hdr;
    LOG_STAGE.count = 0;
    insert_new(3, c"frozen".as_ptr().cast());
    insert_new(2, c"write".as_ptr().cast());
    insert_new(1, c"read".as_ptr().cast());
    __cxa_atexit(log_stage_dtor, (&raw mut LOG_STAGE).cast(), (&raw const __dso_handle).cast_mut());
}

/// `log_stage[stage]`: inserts a null entry if the stage is missing.
pub(super) unsafe fn log_stage_lookup(stage: i32) -> *const u8 {
    let mut x = LOG_STAGE.parent;
    while !x.is_null() {
        let k = *fld::<i32>(x, N_KEY);
        if stage == k {
            return *fld::<*const u8>(x, N_VAL);
        }
        x = if stage < k { *fld::<*mut u8>(x, N_LEFT) } else { *fld::<*mut u8>(x, N_RIGHT) };
    }
    let z = insert_new(stage, core::ptr::null());
    *fld::<*const u8>(z, N_VAL)
}

// --- UniqueFunction<void()> ------------------------------------------------------

/// `UniqueFunction<void()>`: a pointer to an `Impl` (vtable: D1, D0, call).
pub(super) unsafe fn uf_call(f: *mut u8) {
    let g: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(f, 0x10));
    g(f)
}
/// `~UniqueFunction()`
pub(super) unsafe fn uf_delete(f: *mut u8) {
    if !f.is_null() {
        let g: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(vfn(f, 8));
        g(f)
    }
}

#[repr(C)]
struct VTable5([*const u8; 5]);
unsafe impl Sync for VTable5 {}
#[repr(C)]
pub(super) struct SiTypeInfo(pub(super) [*const u8; 3]);
unsafe impl Sync for SiTypeInfo {}
const _: () = assert!(core::mem::size_of::<SiTypeInfo>() == 24 && core::mem::size_of::<VTable5>() == 40);

extern "C" {
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    pub(super) static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE"]
    static UF_VOID_IMPL_TI: [u8; 0];
}

/// The lambda `[this, cb = std::move(when_synchronized)]() noexcept` of
/// `async_complete_writes`, in a `UniqueFunction<void()>::SpecificImpl`:
/// vptr, `this`, `cb`.
const ACW_SIZE: usize = 0x18;
const ACW_THIS: usize = 8;
const ACW_CB: usize = 0x10;

static ACW_TS: [u8; 102] =
    *b"N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZNS_11Transaction21async_complete_writesES3_EUlvE_EE\0";
static ACW_TI: SiTypeInfo = SiTypeInfo([
    (&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16),
    ACW_TS.as_ptr(),
    (&raw const UF_VOID_IMPL_TI).cast::<u8>(),
]);
static ACW_VTABLE: VTable5 = VTable5([
    core::ptr::null(),
    &ACW_TI as *const SiTypeInfo as *const u8,
    acw_d1 as *const u8,
    acw_d0 as *const u8,
    acw_call as *const u8,
]);

unsafe extern "C-unwind" fn acw_d1(p: *mut u8) {
    *(p as *mut *const u8) = ACW_VTABLE.0.as_ptr().add(2).cast();
    uf_delete(*fld::<*mut u8>(p, ACW_CB));
}
unsafe extern "C-unwind" fn acw_d0(p: *mut u8) {
    acw_d1(p);
    operator_delete_sized(p, ACW_SIZE);
}
unsafe extern "C-unwind" fn acw_call(p: *mut u8) {
    crate::cxx::noexcept(|| super::async_complete_lambda_body(*fld::<*mut u8>(p, ACW_THIS), *fld::<*mut u8>(p, ACW_CB)))
}

/// `UniqueFunction<void()>(lambda)`: `new SpecificImpl{this, cb}`.
pub(super) unsafe fn new_async_complete_lambda(this: *mut u8, cb: *mut u8) -> *mut u8 {
    struct CbGuard(*mut u8);
    impl Drop for CbGuard {
        fn drop(&mut self) {
            unsafe { uf_delete(self.0) }
        }
    }
    let g = CbGuard(cb);
    let p = crate::cxx::operator_new(ACW_SIZE);
    core::mem::forget(g);
    *(p as *mut *const u8) = ACW_VTABLE.0.as_ptr().add(2).cast();
    *fld::<*mut u8>(p, ACW_THIS) = this;
    *fld::<*mut u8>(p, ACW_CB) = cb;
    p
}
