//! Port of `object-store/c_api/realm.cpp`: the `realm_t` entry points
//! (open, transactions, async writes, refresh, freeze, compact, convert,
//! remove table, thread-safe references) and the C API's binding context.
//!
//! `CBindingContext` (`c_api/realm.hpp`) is a `BindingContext` with three
//! callback registries, each a `std::map<uint64_t, ...>` plus the next token:
//! realm-changed and schema-changed callbacks (`UniqueFunction` values) and
//! pending-refresh callbacks (`pair<version, UniqueFunction>` values). The
//! maps are libstdc++ red-black trees, mirrored here node for node with
//! libstdc++'s own rebalancing functions, so allocation and destruction order
//! match the oracle.
//!
//! The callbacks the C API registers are `UniqueFunction` implementations of
//! four lambdas, each `{callback, UserdataPtr{deleter, userdata}}`; their
//! vtables and typeinfo are local, as in the oracle. The data that other
//! objects can share (vtables and typeinfo of `CBindingContext`,
//! `BindingContext` and the callback-token classes) comes from
//! `migration/tools/gen_rtti.py` (`realm_rtti.s`), weak; the functions they
//! name are Rust, published as weak aliases. `c_api/schema.o` also emits the
//! inline `BindingContext` members, so those must stay weak.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::handles::{realm_handle_init, RealmHandle};
use super::set::throw_tsr_mismatch;
use super::wrap_err;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::db::{sp_add_ref, sp_add_ref_lock, sp_release, sp_weak_add_ref, sp_weak_release};
use crate::object_store::object_store::{table_for_object_type, StringData as OsStringData};
use crate::object_store::shared_realm::{
    self as R, writes as W, OptVersionId, R_BINDING, R_SCHEMA,
};
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr::null_mut;

core::arch::global_asm!(include_str!("realm_rtti.s"), options(att_syntax));

/// `.weak <C++ name>` + `.set <C++ name>, <Rust name>` for each pair.
macro_rules! weak_aliases {
    ($($cxx:literal = $rs:ident;)*) => {
        core::arch::global_asm!(
            $(concat!("    .weak ", $cxx, "\n    .set ", $cxx, ", ", stringify!($rs), "\n"),)*
            options(att_syntax)
        );
    };
}

weak_aliases! {
    "_ZN5realm14BindingContextD1Ev" = realm_rs_rlm_bc_d1;
    "_ZN5realm14BindingContextD2Ev" = realm_rs_rlm_bc_d1;
    "_ZN5realm14BindingContextD0Ev" = realm_rs_rlm_bc_d0;
    "_ZN5realm14BindingContext23will_send_notificationsEv" = realm_rs_rlm_bc_nop;
    "_ZN5realm14BindingContext22did_send_notificationsEv" = realm_rs_rlm_bc_nop;
    "_ZN5realm14BindingContext13before_notifyEv" = realm_rs_rlm_bc_nop;
    "_ZN5realm14BindingContext17changes_availableEv" = realm_rs_rlm_bc_nop;
    "_ZN5realm14BindingContext17get_observed_rowsEv" = realm_rs_rlm_bc_get_observed_rows;
    "_ZN5realm14BindingContext11will_changeERKSt6vectorINS0_13ObserverStateESaIS2_EERKS1_IPvSaIS7_EE" = realm_rs_rlm_bc_nop;
    "_ZN5realm14BindingContext10did_changeERKSt6vectorINS0_13ObserverStateESaIS2_EERKS1_IPvSaIS7_EEb" = realm_rs_rlm_bc_nop;
    "_ZN5realm14BindingContext17schema_did_changeERKNS_6SchemaE" = realm_rs_rlm_bc_nop;

    "_ZN5realm5c_api15CBindingContextD1Ev" = realm_rs_rlm_cbc_d1;
    "_ZN5realm5c_api15CBindingContextD2Ev" = realm_rs_rlm_cbc_d1;
    "_ZN5realm5c_api15CBindingContextD0Ev" = realm_rs_rlm_cbc_d0;
    "_ZN5realm5c_api15CBindingContext3getESt10shared_ptrINS_5RealmEE" = realm_rs_rlm_cbc_get;
    "_ZN5realm5c_api15CBindingContext10did_changeERKSt6vectorINS_14BindingContext13ObserverStateESaIS4_EERKS2_IPvSaIS9_EEb" = realm_rs_rlm_cbc_did_change;
    "_ZN5realm5c_api15CBindingContext17schema_did_changeERKNS_6SchemaE" = realm_rs_rlm_cbc_schema_did_change;

    "_ZN26realm_callback_token_realmD1Ev" = realm_rs_rlm_tok_realm_d1;
    "_ZN26realm_callback_token_realmD2Ev" = realm_rs_rlm_tok_realm_d1;
    "_ZN26realm_callback_token_realmD0Ev" = realm_rs_rlm_tok_realm_d0;
    "_ZN27realm_callback_token_schemaD1Ev" = realm_rs_rlm_tok_schema_d1;
    "_ZN27realm_callback_token_schemaD2Ev" = realm_rs_rlm_tok_schema_d1;
    "_ZN27realm_callback_token_schemaD0Ev" = realm_rs_rlm_tok_schema_d0;
    "_ZN28realm_refresh_callback_tokenD1Ev" = realm_rs_rlm_tok_refresh_d1;
    "_ZN28realm_refresh_callback_tokenD2Ev" = realm_rs_rlm_tok_refresh_d1;
    "_ZN28realm_refresh_callback_tokenD0Ev" = realm_rs_rlm_tok_refresh_d0;
}

// The four lambda implementations (`UniqueFunction<...>::SpecificImpl<...>`),
// slot for slot as in the oracle: offset-to-top, typeinfo, D1, D0, call.
core::arch::global_asm!(
    r#"
    .section .rodata.realm_rs_rlm_names,"a"
    .p2align 4
realm_rs_rlm_ts_begin_write:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZ23realm_async_begin_writeEUlvE_EE"
    .p2align 4
realm_rs_rlm_ts_commit:
    .asciz "*N5realm4util14UniqueFunctionIFvNSt15__exception_ptr13exception_ptrEEE12SpecificImplIZ18realm_async_commitEUlS3_E_EE"
    .p2align 4
realm_rs_rlm_ts_changed:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZ32realm_add_realm_changed_callbackEUlvE_EE"
    .p2align 4
realm_rs_rlm_ts_refresh:
    .asciz "*N5realm4util14UniqueFunctionIFvvEE12SpecificImplIZ32realm_add_realm_refresh_callbackEUlvE_EE"
    .p2align 4
realm_rs_rlm_ts_schema:
    .asciz "*N5realm4util14UniqueFunctionIFvRKNS_6SchemaEEE12SpecificImplIZ33realm_add_schema_changed_callbackEUlS4_E_EE"

    .section .data.rel.ro.realm_rs_rlm_rtti,"aw"
    .p2align 3
realm_rs_rlm_ti_begin_write:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_rlm_ts_begin_write
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
realm_rs_rlm_ti_commit:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_rlm_ts_commit
    .quad _ZTIN5realm4util14UniqueFunctionIFvNSt15__exception_ptr13exception_ptrEEE4ImplE
realm_rs_rlm_ti_changed:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_rlm_ts_changed
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
realm_rs_rlm_ti_refresh:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_rlm_ts_refresh
    .quad _ZTIN5realm4util14UniqueFunctionIFvvEE4ImplE
realm_rs_rlm_ti_schema:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_rlm_ts_schema
    .quad _ZTIN5realm4util14UniqueFunctionIFvRKNS_6SchemaEEE4ImplE

    .globl realm_rs_rlm_vt_begin_write
    .hidden realm_rs_rlm_vt_begin_write
realm_rs_rlm_vt_begin_write:
    .quad 0
    .quad realm_rs_rlm_ti_begin_write
    .quad realm_rs_rlm_fn_begin_write_d1
    .quad realm_rs_rlm_fn_begin_write_d0
    .quad realm_rs_rlm_fn_call

    .globl realm_rs_rlm_vt_commit
    .hidden realm_rs_rlm_vt_commit
realm_rs_rlm_vt_commit:
    .quad 0
    .quad realm_rs_rlm_ti_commit
    .quad realm_rs_rlm_fn_commit_d1
    .quad realm_rs_rlm_fn_commit_d0
    .quad realm_rs_rlm_fn_commit_call

    .globl realm_rs_rlm_vt_changed
    .hidden realm_rs_rlm_vt_changed
realm_rs_rlm_vt_changed:
    .quad 0
    .quad realm_rs_rlm_ti_changed
    .quad realm_rs_rlm_fn_changed_d1
    .quad realm_rs_rlm_fn_changed_d0
    .quad realm_rs_rlm_fn_call

    .globl realm_rs_rlm_vt_refresh
    .hidden realm_rs_rlm_vt_refresh
realm_rs_rlm_vt_refresh:
    .quad 0
    .quad realm_rs_rlm_ti_refresh
    .quad realm_rs_rlm_fn_refresh_d1
    .quad realm_rs_rlm_fn_refresh_d0
    .quad realm_rs_rlm_fn_call

    .globl realm_rs_rlm_vt_schema
    .hidden realm_rs_rlm_vt_schema
realm_rs_rlm_vt_schema:
    .quad 0
    .quad realm_rs_rlm_ti_schema
    .quad realm_rs_rlm_fn_schema_d1
    .quad realm_rs_rlm_fn_schema_d0
    .quad realm_rs_rlm_fn_schema_call
    .text
"#,
    options(att_syntax)
);

extern "C" {
    static realm_rs_rlm_vt_begin_write: u8;
    static realm_rs_rlm_vt_commit: u8;
    static realm_rs_rlm_vt_changed: u8;
    static realm_rs_rlm_vt_refresh: u8;
    static realm_rs_rlm_vt_schema: u8;

    #[link_name = "_ZTVN5realm5c_api15CBindingContextE"]
    static VT_CBINDING_CONTEXT: u8;
    #[link_name = "_ZTVN5realm14BindingContextE"]
    static VT_BINDING_CONTEXT: u8;
    #[link_name = "_ZTIN5realm5c_api15CBindingContextE"]
    static TI_CBINDING_CONTEXT: u8;
    #[link_name = "_ZTIN5realm14BindingContextE"]
    static TI_BINDING_CONTEXT: u8;
    #[link_name = "_ZTV26realm_callback_token_realm"]
    static VT_TOKEN_REALM: u8;
    #[link_name = "_ZTV27realm_callback_token_schema"]
    static VT_TOKEN_SCHEMA: u8;
    #[link_name = "_ZTV28realm_refresh_callback_token"]
    static VT_TOKEN_REFRESH: u8;
    #[link_name = "_ZTI27realm_thread_safe_reference"]
    static TI_TSR: u8;
    #[link_name = "_ZTIN12shared_realm21thread_safe_referenceE"]
    static TI_REALM_TSR: u8;

    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;

    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn raw_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt28_Rb_tree_rebalance_for_erasePSt18_Rb_tree_node_baseRS_"]
    fn raw_rebalance_for_erase(z: *mut u8, header: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn raw_increment(n: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn raw_decrement(n: *mut u8) -> *mut u8;
}

extern "C-unwind" {
    #[link_name = "_ZN5realm19ThreadSafeReferenceC1EOS0_"]
    fn tsr_c1_move(this: *mut u8, other: *mut u8);
    #[link_name = "_ZN5realm19ThreadSafeReferenceD1Ev"]
    fn tsr_d1(this: *mut u8);
    #[link_name = "_ZSt17rethrow_exceptionNSt15__exception_ptr13exception_ptrE"]
    fn rethrow_exception(e: *mut *mut u8) -> !;
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr9_M_addrefEv"]
    fn exception_ptr_addref(e: *mut *mut u8);
    #[link_name = "_ZNSt15__exception_ptr13exception_ptr10_M_releaseEv"]
    fn exception_ptr_release(e: *mut *mut u8);
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(what: *const u8) -> !;
    #[link_name = "_ZSt20__throw_length_errorPKc"]
    fn throw_length_error(what: *const u8) -> !;
}

// libstdc++'s red-black tree primitives, typed (declared on `u8` like the
// other modules, which share the symbols).

/// # Safety
/// As `std::_Rb_tree_insert_and_rebalance`: `z` unlinked, `p` in the tree of `header`.
unsafe fn rb_insert_and_rebalance(left: bool, z: *mut RbNode, p: *mut RbNode, header: *mut RbNode) {
    // SAFETY: caller contract.
    unsafe { raw_insert_and_rebalance(left, z.cast(), p.cast(), header.cast()) }
}
/// # Safety
/// `z` is a node of the tree of `header`.
unsafe fn rb_rebalance_for_erase(z: *mut RbNode, header: *mut RbNode) -> *mut RbNode {
    // SAFETY: caller contract.
    unsafe { raw_rebalance_for_erase(z.cast(), header.cast()).cast() }
}
/// # Safety
/// `n` is a node (not the end) of a live tree.
unsafe fn rb_increment(n: *mut RbNode) -> *mut RbNode {
    // SAFETY: caller contract.
    unsafe { raw_increment(n.cast()).cast() }
}
/// # Safety
/// `n` is a node (not the first) or the header of a live tree.
unsafe fn rb_decrement(n: *mut RbNode) -> *mut RbNode {
    // SAFETY: caller contract.
    unsafe { raw_decrement(n.cast()).cast() }
}

/// `strlen(s)`.
///
/// # Safety
/// `s` is NUL-terminated.
unsafe fn strlen(s: *const u8) -> usize {
    // SAFETY: caller contract.
    unsafe { core::ffi::CStr::from_ptr(s.cast()) }.count_bytes()
}

/// Offset of a vtable's primary address point (past offset-to-top and RTTI).
const VT_ADDRESS_POINT: usize = 0x10;
/// `UniqueFunction::Impl` vtable slots (from the address point).
const VS_DELETE: usize = 0x08;
const VS_CALL: usize = 0x10;
const WRAPC_COOKIE: u64 = 0xdead_beef_dead_beef;
/// `REALM_ASSERT_RELEASE(n == sizeof(SharedRealm))` lines in realm.cpp.
const LINE_FROM_NATIVE: i64 = 109;
const LINE_GET_NATIVE: i64 = 116;
const REALM_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/realm.cpp\0");
const NATIVE_SIZE_ASSERT: &[u8] = b"Assertion failed: n == sizeof(SharedRealm)\0";

fn vptr(vt: &u8) -> *const u8 {
    (vt as *const u8).wrapping_add(VT_ADDRESS_POINT)
}

// ---------------------------------------------------------------------------
// shared_ptr helpers
// ---------------------------------------------------------------------------

type Sp = [*mut u8; 2];

/// An owned `shared_ptr` reference, released on drop (`~shared_ptr`).
struct OwnedSp(Sp);
impl OwnedSp {
    /// A copy of `*src` (`__shared_count(const __shared_count&)`).
    ///
    /// # Safety
    /// `src` points at a live `shared_ptr`.
    unsafe fn copy(src: *const Sp) -> Self {
        // SAFETY: caller contract.
        let sp = unsafe { *src };
        if !sp[1].is_null() {
            // SAFETY: `sp[1]` is the live control block of `src`.
            unsafe { sp_add_ref(sp[1]) };
        }
        OwnedSp(sp)
    }
    fn null() -> Self {
        OwnedSp([null_mut(); 2])
    }
    /// Hands the reference over to the caller.
    fn take(mut self) -> Sp {
        core::mem::replace(&mut self.0, [null_mut(); 2])
    }
}
impl Drop for OwnedSp {
    fn drop(&mut self) {
        if !self.0[1].is_null() {
            // SAFETY: this object holds one reference on the control block.
            unsafe { sp_release(self.0[1]) }
        }
    }
}

/// The `shared_ptr<Realm>` inside a `realm_t`.
fn realm_sp(realm: *const u8) -> *const Sp {
    realm.wrapping_add(offset_of!(RealmHandle, realm)).cast()
}

/// `realm_t::get()`.
///
/// # Safety
/// `realm` is a live `realm_t`.
unsafe fn realm_ptr(realm: *const u8) -> *mut u8 {
    // SAFETY: caller contract.
    unsafe { (*realm.cast::<RealmHandle>()).realm }
}

/// A fresh handle block freed again (sized delete) if dropped before release.
struct NewBlock {
    p: *mut u8,
    size: usize,
}
impl NewBlock {
    /// # Safety
    /// Plain `operator new(size)`; it may throw `std::bad_alloc`.
    unsafe fn alloc(size: usize) -> Self {
        // SAFETY: caller contract.
        NewBlock { p: unsafe { operator_new(size) }, size }
    }
    fn release(self) -> *mut u8 {
        let p = self.p;
        core::mem::forget(self);
        p
    }
}
impl Drop for NewBlock {
    fn drop(&mut self) {
        // SAFETY: `p` came from `operator new(size)` and was never handed out.
        unsafe { operator_delete(self.p, self.size) }
    }
}

// ---------------------------------------------------------------------------
// The UniqueFunction implementations of the C API's lambdas
// ---------------------------------------------------------------------------

/// `UniqueFunction<...>::SpecificImpl<lambda>`: vptr, then the lambda
/// `{callback, UserdataPtr{deleter, userdata}}`.
#[repr(C)]
struct CallbackImpl {
    vptr: *const u8,
    callback: *const c_void,
    free_userdata: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
    userdata: *mut c_void,
}
const _: () = assert!(size_of::<CallbackImpl>() == 0x20 && offset_of!(CallbackImpl, userdata) == 0x18);

/// The lambda captured outside `wrap_err`: its `UserdataPtr` frees the
/// userdata on scope exit unless it was moved into a `UniqueFunction`.
struct Lambda {
    callback: *const c_void,
    free_userdata: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
    userdata: *mut c_void,
}
impl Lambda {
    /// `UniqueFunction(std::move(lambda))`: a new implementation of the given
    /// vtable that takes the userdata over.
    ///
    /// # Safety
    /// `vt` is one of the four lambda vtables.
    unsafe fn make_function(&mut self, vt: &u8) -> UniqueFunction {
        // SAFETY: `operator new` may throw; the lambda keeps its userdata then.
        let p = unsafe { operator_new(size_of::<CallbackImpl>()) }.cast::<CallbackImpl>();
        // SAFETY: `p` is a fresh 0x20-byte block.
        unsafe {
            p.write(CallbackImpl {
                vptr: vptr(vt),
                callback: self.callback,
                free_userdata: self.free_userdata,
                userdata: self.userdata,
            });
        }
        self.userdata = null_mut();
        UniqueFunction(p.cast())
    }
}
impl Drop for Lambda {
    fn drop(&mut self) {
        if let (false, Some(f)) = (self.userdata.is_null(), self.free_userdata) {
            // SAFETY: the userdata is still owned here; its deleter runs once.
            unsafe { f(self.userdata) }
        }
    }
}

/// `UniqueFunction`: an owning pointer to an `Impl`, deleted through its
/// vtable's deleting destructor.
struct UniqueFunction(*mut u8);
impl UniqueFunction {
    fn take(&mut self) -> *mut u8 {
        core::mem::replace(&mut self.0, null_mut())
    }
}
impl Drop for UniqueFunction {
    fn drop(&mut self) {
        // SAFETY: a non-null pointer is a live, owned Impl.
        unsafe { impl_delete(self.0) }
    }
}

/// `delete impl` (virtual), for a possibly null `Impl*`.
///
/// # Safety
/// `p` is null or a live, owned heap `UniqueFunction::Impl`.
unsafe fn impl_delete(p: *mut u8) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is a polymorphic Impl; slot 1 is its deleting destructor.
    unsafe {
        let vt = *(p as *const *const u8);
        let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(*(vt.add(VS_DELETE) as *const *const u8));
        d0(p)
    }
}

/// `impl->call(args...)` for a `void()` or `void(const Schema&)` function.
///
/// # Safety
/// `p` is a live `UniqueFunction::Impl` taking at most the one pointer.
unsafe fn impl_call(p: *mut u8, arg: *const u8) {
    // SAFETY: slot 2 of a polymorphic Impl is `call`.
    unsafe {
        let vt = *(p as *const *const u8);
        let call: unsafe extern "C-unwind" fn(*mut u8, *const u8) = core::mem::transmute(*(vt.add(VS_CALL) as *const *const u8));
        call(p, arg)
    }
}

/// `~SpecificImpl()`: the vptr, then the `UserdataPtr`.
///
/// # Safety
/// `this` is a live `CallbackImpl` of the vtable `vt`.
unsafe fn callback_impl_destroy(this: *mut u8, vt: &u8) {
    let p = this.cast::<CallbackImpl>();
    // SAFETY: `this` is live and destroyed once.
    unsafe {
        (*p).vptr = vptr(vt);
        let ud = (*p).userdata;
        if let (false, Some(f)) = (ud.is_null(), (*p).free_userdata) {
            f(ud)
        }
    }
}

macro_rules! callback_impl_dtors {
    ($($d1:ident, $d0:ident, $vt:ident;)*) => {$(
        /// # Safety
        /// `this` is a live implementation of this lambda.
        #[no_mangle]
        unsafe extern "C-unwind" fn $d1(this: *mut u8) {
            // SAFETY: forwarded caller contract.
            unsafe { callback_impl_destroy(this, &$vt) }
        }
        /// # Safety
        /// `this` is a live, heap implementation of this lambda.
        #[no_mangle]
        unsafe extern "C-unwind" fn $d0(this: *mut u8) {
            // SAFETY: forwarded caller contract; the block is freed after.
            unsafe {
                callback_impl_destroy(this, &$vt);
                operator_delete(this, size_of::<CallbackImpl>());
            }
        }
    )*};
}

callback_impl_dtors! {
    realm_rs_rlm_fn_begin_write_d1, realm_rs_rlm_fn_begin_write_d0, realm_rs_rlm_vt_begin_write;
    realm_rs_rlm_fn_commit_d1, realm_rs_rlm_fn_commit_d0, realm_rs_rlm_vt_commit;
    realm_rs_rlm_fn_changed_d1, realm_rs_rlm_fn_changed_d0, realm_rs_rlm_vt_changed;
    realm_rs_rlm_fn_refresh_d1, realm_rs_rlm_fn_refresh_d0, realm_rs_rlm_vt_refresh;
    realm_rs_rlm_fn_schema_d1, realm_rs_rlm_fn_schema_d0, realm_rs_rlm_vt_schema;
}

/// `call(const Schema& schema)` of the `realm_add_schema_changed_callback`
/// lambda: `new realm_schema_t(&schema)`, `callback(userdata, c_schema)`,
/// then `realm_release(c_schema)`.
///
/// # Safety
/// `this` is a live implementation of that lambda; `schema` a live `Schema`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_fn_schema_call(this: *mut u8, schema: *const u8) {
    let p = this.cast::<CallbackImpl>();
    // SAFETY: plain allocation.
    let h = unsafe { operator_new(size_of::<super::handles::SchemaHandle>()) };
    // SAFETY: `h` is a fresh handle block; the schema outlives the call.
    unsafe { super::handles::schema_handle_init(h, null_mut(), schema) };
    // SAFETY: the callback is a `realm_on_schema_change_func_t`.
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut c_void, *const u8) = core::mem::transmute((*p).callback);
        f((*p).userdata, h);
        super::util::realm_release(h);
    }
}

/// `call()` of the three `void()` lambdas: `callback(userdata.get())`.
///
/// # Safety
/// `this` is a live implementation of one of them.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_fn_call(this: *mut u8) {
    let p = this.cast::<CallbackImpl>();
    // SAFETY: the callback is a `void(*)(realm_userdata_t)` C function.
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut c_void) = core::mem::transmute((*p).callback);
        f((*p).userdata)
    }
}

/// `call(std::exception_ptr&&)` of the `realm_async_commit` lambda: the
/// argument is moved into the by-value parameter `err`; an error is
/// rethrown (from a copy) and a `std::exception` reported with its `what()`,
/// otherwise the callback gets `(userdata, false, nullptr)`.
///
/// # Safety
/// `this` is a live implementation of that lambda; `arg` a live `exception_ptr`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_fn_commit_call(this: *mut u8, arg: *mut *mut u8) {
    /// The lambda's `exception_ptr` parameter, released on scope exit.
    struct Eptr(*mut u8);
    impl Drop for Eptr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: this object holds one reference.
                unsafe { exception_ptr_release(&mut self.0) }
            }
        }
    }
    let p = this.cast::<CallbackImpl>();
    // SAFETY: `arg` is a live exception_ptr, moved from.
    let err = Eptr(unsafe { core::mem::replace(&mut *arg, null_mut()) });
    // SAFETY: the callback is a `realm_async_commit_func_t`.
    let f: unsafe extern "C-unwind" fn(*mut c_void, bool, *const u8) = unsafe { core::mem::transmute((*p).callback) };
    // SAFETY: `p` is live for the whole call.
    let userdata = unsafe { (*p).userdata };
    if err.0.is_null() {
        // SAFETY: a plain C callback call.
        unsafe { f(userdata, false, core::ptr::null()) };
        return;
    }
    // SAFETY: the body rethrows a live exception_ptr; the handler runs inside
    // the `catch (const std::exception& e)` clause with `e`.
    unsafe {
        R::catch_std_exception(
            || {
                let mut copy = Eptr(err.0);
                exception_ptr_addref(&mut copy.0);
                rethrow_exception(&mut copy.0)
            },
            |e| {
                let vt = *(e as *const *const u8);
                let what: unsafe extern "C-unwind" fn(*const u8) -> *const u8 = core::mem::transmute(*(vt.add(0x10) as *const *const u8));
                f(userdata, true, what(e))
            },
        );
    }
}

// ---------------------------------------------------------------------------
// std::map<uint64_t, ...> (libstdc++ _Rb_tree)
// ---------------------------------------------------------------------------

/// `_Rb_tree_node_base`.
#[repr(C)]
struct RbNode {
    color: u32,
    parent: *mut RbNode,
    left: *mut RbNode,
    right: *mut RbNode,
}

/// `std::map<uint64_t, V>`: the (empty) comparator, the header, the count.
#[repr(C)]
struct Map {
    _cmp: usize,
    header: RbNode,
    count: usize,
}
const _: () = assert!(size_of::<Map>() == 0x30 && offset_of!(Map, header) == 0x08);

/// A map node: base, key, then the value; the value's `UniqueFunction` is at
/// `func_off` and the node is `size` bytes.
#[derive(Clone, Copy)]
struct NodeKind {
    func_off: usize,
    size: usize,
}
/// `pair<const uint64_t, UniqueFunction<...>>` nodes.
const FN_NODE: NodeKind = NodeKind { func_off: 0x28, size: 0x30 };
/// `pair<const uint64_t, pair<uint64_t, UniqueFunction<void()>>>` nodes.
const VERSION_NODE: NodeKind = NodeKind { func_off: 0x30, size: 0x38 };
const NODE_KEY: usize = 0x20;
const NODE_VERSION: usize = 0x28;

/// # Safety
/// `n` is a live map node.
unsafe fn key(n: *const RbNode) -> u64 {
    // SAFETY: caller contract; the key follows the node base.
    unsafe { *(n.cast::<u8>().add(NODE_KEY) as *const u64) }
}

/// # Safety
/// `n` is a live map node of kind `k`.
unsafe fn node_func(n: *mut RbNode, k: NodeKind) -> *mut *mut u8 {
    // SAFETY: caller contract.
    unsafe { n.cast::<u8>().add(k.func_off).cast() }
}

/// The default-constructed map (`_Rb_tree_impl()`).
///
/// # Safety
/// `m` is writable.
unsafe fn map_init(m: *mut Map) {
    // SAFETY: caller contract.
    unsafe {
        let h = &raw mut (*m).header;
        (*m).header.color = 0;
        (*m).header.parent = null_mut();
        (*m).header.left = h;
        (*m).header.right = h;
        (*m).count = 0;
    }
}

/// `_M_drop_node`: the value's `UniqueFunction`, then the node.
///
/// # Safety
/// `n` is a live, unlinked node of kind `k`.
unsafe fn drop_node(n: *mut RbNode, k: NodeKind) {
    // SAFETY: caller contract.
    unsafe {
        impl_delete(*node_func(n, k));
        operator_delete(n.cast(), k.size);
    }
}

/// `_M_erase(x)`: the subtree, right first, without rebalancing.
///
/// # Safety
/// `x` is null or the root of a subtree of live nodes of kind `k`.
unsafe fn erase_subtree(mut x: *mut RbNode, k: NodeKind) {
    while !x.is_null() {
        // SAFETY: `x` is a live node; its children are erased before it.
        unsafe {
            erase_subtree((*x).right, k);
            let y = (*x).left;
            drop_node(x, k);
            x = y;
        }
    }
}

/// `map.erase(key)`: `equal_range`, then the whole tree cleared when the
/// range spans it, else each node unlinked and dropped.
///
/// # Safety
/// `m` is a live map of nodes of kind `k`.
unsafe fn map_erase(m: *mut Map, k_: u64, k: NodeKind) {
    // SAFETY: `m` and its nodes are live.
    unsafe {
        let header = &raw mut (*m).header;
        // equal_range: keys are unique, so the range is the node or empty.
        let mut x = (*m).header.parent;
        let mut y = header;
        let mut first = header;
        let mut last = header;
        let mut found = false;
        while !x.is_null() {
            if key(x) < k_ {
                x = (*x).right;
            } else if k_ < key(x) {
                y = x;
                x = (*x).left;
            } else {
                // lower_bound(left, x) and upper_bound(right, y)
                let (mut xl, mut yl) = ((*x).left, x);
                while !xl.is_null() {
                    if key(xl) < k_ {
                        xl = (*xl).right;
                    } else {
                        yl = xl;
                        xl = (*xl).left;
                    }
                }
                let (mut xu, mut yu) = ((*x).right, y);
                while !xu.is_null() {
                    if k_ < key(xu) {
                        yu = xu;
                        xu = (*xu).left;
                    } else {
                        xu = (*xu).right;
                    }
                }
                first = yl;
                last = yu;
                found = true;
                break;
            }
        }
        if !found {
            first = y;
            last = y;
        }
        if first == (*m).header.left && last == header {
            // clear()
            erase_subtree((*m).header.parent, k);
            (*m).header.parent = null_mut();
            (*m).header.left = header;
            (*m).header.right = header;
            (*m).count = 0;
            return;
        }
        while first != last {
            let next = rb_increment(first);
            let n = rb_rebalance_for_erase(first, header);
            drop_node(n, k);
            (*m).count -= 1;
            first = next;
        }
    }
}

/// `_M_get_insert_unique_pos(k)`: `(x, p)`; a null `p` means the key exists.
///
/// # Safety
/// `m` is a live map.
unsafe fn get_insert_unique_pos(m: *mut Map, k_: u64) -> (*mut RbNode, *mut RbNode) {
    // SAFETY: `m` and its nodes are live.
    unsafe {
        let header = &raw mut (*m).header;
        let mut x = (*m).header.parent;
        let mut y = header;
        let mut comp = true;
        while !x.is_null() {
            y = x;
            comp = k_ < key(x);
            x = if comp { (*x).left } else { (*x).right };
        }
        let mut j = y;
        if comp {
            if j == (*m).header.left {
                return (x, y);
            }
            j = rb_decrement(j);
        }
        if key(j) < k_ {
            return (x, y);
        }
        (j, null_mut())
    }
}

/// `map.emplace_hint(map.end(), key, ...)` for a node already built (as
/// `_M_create_node` does first): appended after the rightmost node when its
/// key is larger, else placed by `_M_get_insert_unique_pos`; a duplicate is
/// dropped again.
///
/// # Safety
/// `m` is a live map of nodes of kind `k`; `n` a fresh node with its key set.
unsafe fn map_emplace_hint_end(m: *mut Map, n: *mut RbNode, k: NodeKind) {
    // SAFETY: `m`, its nodes and `n` are live.
    unsafe {
        let header = &raw mut (*m).header;
        let k_ = key(n);
        let (x, p) = if (*m).count != 0 && key((*m).header.right) < k_ {
            (null_mut(), (*m).header.right)
        } else {
            get_insert_unique_pos(m, k_)
        };
        if p.is_null() {
            drop_node(n, k);
            return;
        }
        let left = !x.is_null() || p == header || k_ < key(p);
        rb_insert_and_rebalance(left, n, p, header);
        (*m).count += 1;
    }
}

/// `CallbackRegistry<...>` / `CallbackRegistryWithVersion<>`.
#[repr(C)]
struct Registry {
    callbacks: Map,
    next_token: u64,
}
const _: () = assert!(size_of::<Registry>() == 0x38);

// ---------------------------------------------------------------------------
// BindingContext / CBindingContext
// ---------------------------------------------------------------------------

/// `BindingContext`: vptr, then `std::weak_ptr<Realm> realm`.
#[repr(C)]
struct BindingContext {
    vptr: *const u8,
    realm: *mut u8,
    realm_ctrl: *mut u8,
}
const _: () = assert!(size_of::<BindingContext>() == 0x18);

/// `c_api::CBindingContext`.
#[repr(C)]
pub(crate) struct CBindingContext {
    base: BindingContext,
    realm_changed: Registry,
    pending_refresh: Registry,
    schema_changed: Registry,
}
const _: () = assert!(size_of::<CBindingContext>() == 0xc0);
const _: () = assert!(
    offset_of!(CBindingContext, realm_changed) == 0x18
        && offset_of!(CBindingContext, pending_refresh) == 0x50
        && offset_of!(CBindingContext, schema_changed) == 0x88
);

/// `~BindingContext()`: the vptr, then `~weak_ptr`.
///
/// # Safety
/// `this` is a live `BindingContext` (base), destroyed once.
unsafe fn binding_context_destroy(this: *mut BindingContext) {
    // SAFETY: caller contract.
    unsafe {
        (*this).vptr = vptr(&VT_BINDING_CONTEXT);
        if !(*this).realm_ctrl.is_null() {
            sp_weak_release((*this).realm_ctrl);
        }
    }
}

/// # Safety
/// `this` is a live `BindingContext`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_bc_d1(this: *mut u8) {
    // SAFETY: forwarded caller contract.
    unsafe { binding_context_destroy(this.cast()) }
}
/// # Safety
/// `this` is a heap `BindingContext` of exactly that type.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_bc_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0x18-byte block is freed after.
    unsafe {
        binding_context_destroy(this.cast());
        operator_delete(this, size_of::<BindingContext>());
    }
}
/// The empty default notifications of `BindingContext`.
#[no_mangle]
extern "C" fn realm_rs_rlm_bc_nop() {}
/// `std::vector<ObserverState> get_observed_rows()`: an empty vector.
///
/// # Safety
/// `ret` is the caller's 24-byte return slot.
#[no_mangle]
unsafe extern "C" fn realm_rs_rlm_bc_get_observed_rows(ret: *mut [usize; 3]) -> *mut [usize; 3] {
    // SAFETY: caller contract.
    unsafe { ret.write([0; 3]) };
    ret
}

/// `~CBindingContext()`: the registries (last first), then the base.
///
/// # Safety
/// `this` is a live `CBindingContext`, destroyed once.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_cbc_d1(this: *mut u8) {
    let c = this.cast::<CBindingContext>();
    // SAFETY: `this` is live; each map is torn down once.
    unsafe {
        (*c).base.vptr = vptr(&VT_CBINDING_CONTEXT);
        erase_subtree((*c).schema_changed.callbacks.header.parent, FN_NODE);
        erase_subtree((*c).pending_refresh.callbacks.header.parent, VERSION_NODE);
        erase_subtree((*c).realm_changed.callbacks.header.parent, FN_NODE);
        binding_context_destroy(&raw mut (*c).base);
    }
}
/// # Safety
/// `this` is a heap `CBindingContext`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_cbc_d0(this: *mut u8) {
    // SAFETY: forwarded caller contract; the 0xc0-byte block is freed after.
    unsafe {
        realm_rs_rlm_cbc_d1(this);
        operator_delete(this, size_of::<CBindingContext>());
    }
}

/// `static CBindingContext& CBindingContext::get(SharedRealm realm)`: the
/// argument is the caller's by-value `shared_ptr` temporary. A Realm with no
/// binding context gets `new CBindingContext(realm)` (whose by-value
/// parameter is another copy); the result is `dynamic_cast` from the
/// Realm's context (no check: `REALM_ASSERT` is compiled out).
///
/// # Safety
/// `realm` points at a live `shared_ptr<Realm>` holding a Realm.
#[no_mangle]
pub(crate) unsafe extern "C-unwind" fn realm_rs_rlm_cbc_get(realm: *const Sp) -> *mut CBindingContext {
    // SAFETY: caller contract.
    let r = unsafe { (*realm)[0] };
    let slot = r.wrapping_add(R_BINDING).cast::<*mut u8>();
    // SAFETY: `slot` is the Realm's `m_binding_context`.
    if unsafe { slot.read() }.is_null() {
        // SAFETY: plain allocation; nothing to undo if it throws.
        let c = unsafe { operator_new(size_of::<CBindingContext>()) }.cast::<CBindingContext>();
        // SAFETY: `realm` is live (the constructor's by-value copy).
        let arg = unsafe { OwnedSp::copy(realm) };
        // SAFETY: `c` is a fresh 0xc0-byte block, built in place.
        unsafe {
            (*c).base.vptr = vptr(&VT_CBINDING_CONTEXT);
            for reg in [&raw mut (*c).realm_changed, &raw mut (*c).pending_refresh, &raw mut (*c).schema_changed] {
                (*reg).callbacks._cmp = 0;
                map_init(&raw mut (*reg).callbacks);
                (*reg).next_token = 0;
            }
            // this->realm = realm (weak_ptr from shared_ptr)
            (*c).base.realm = arg.0[0];
            (*c).base.realm_ctrl = null_mut();
            if !arg.0[1].is_null() {
                sp_weak_add_ref(arg.0[1]);
            }
            (*c).base.realm_ctrl = arg.0[1];
            // m_binding_context.reset(c)
            let old = slot.read();
            slot.write(c.cast());
            if !old.is_null() {
                let vt = *(old as *const *const u8);
                let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(*(vt.add(VS_DELETE) as *const *const u8));
                d0(old);
            }
        }
        drop(arg);
    }
    // SAFETY: re-read after the reset, as the oracle does.
    let b = unsafe { *(*realm)[0].wrapping_add(R_BINDING).cast::<*mut u8>() };
    if b.is_null() {
        return null_mut();
    }
    // SAFETY: `b` is a polymorphic BindingContext.
    unsafe { __dynamic_cast(b, &TI_BINDING_CONTEXT, &TI_CBINDING_CONTEXT, 0) }.cast()
}

/// `CBindingContext::get(*realm)` for a `realm_t`: a temporary copy of its
/// `shared_ptr` is passed and released afterwards.
///
/// # Safety
/// `realm` is a live `realm_t`.
unsafe fn binding_context_of(realm: *const u8) -> *mut CBindingContext {
    // SAFETY: the handle's shared_ptr is live.
    let tmp = unsafe { OwnedSp::copy(realm_sp(realm)) };
    // SAFETY: `tmp` holds the Realm.
    unsafe { realm_rs_rlm_cbc_get(&tmp.0) }
}

/// `did_change(...)`: pending-refresh callbacks whose version has been
/// reached run (and are removed) when the Realm is still alive, then every
/// realm-changed callback runs.
///
/// # Safety
/// `this` is a live `CBindingContext`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_cbc_did_change(this: *mut u8, _observed: *const u8, _invalidated: *const u8, _version_changed: u32) {
    let c = this.cast::<CBindingContext>();
    // SAFETY: `this` is live.
    let ctrl = unsafe { (*c).base.realm_ctrl };
    // SAFETY: a non-null control block is live (the weak reference holds it).
    if !ctrl.is_null() && unsafe { sp_add_ref_lock(ctrl) } {
        let ptr = OwnedSp([
            // SAFETY: `this` is live.
            unsafe { (*c).base.realm },
            ctrl,
        ]);
        if !ptr.0[0].is_null() {
            // SAFETY: the Realm is alive while `ptr` holds it.
            let version = unsafe { R::read_transaction_version(ptr.0[0]) }.version;
            // SAFETY: the registry is live.
            unsafe { invoke_pending(&raw mut (*c).pending_refresh, version) };
        }
        drop(ptr);
    }
    // SAFETY: the registry is live; callbacks may not erase their own node.
    unsafe {
        let m = &raw mut (*c).realm_changed.callbacks;
        let header = &raw mut (*m).header;
        let mut n = (*m).header.left;
        while n != header {
            impl_call(*node_func(n, FN_NODE), core::ptr::null());
            n = rb_increment(n);
        }
    }
}

/// `std::vector<uint64_t>` grown as libstdc++ does.
struct TokenVec {
    begin: *mut u64,
    end: *mut u64,
    cap: *mut u64,
}
impl TokenVec {
    fn len(&self) -> usize {
        (self.end as usize - self.begin as usize) / 8
    }
    /// `push_back`, with `_M_realloc_append` (doubling) when full.
    ///
    /// # Safety
    /// The vector's pointers describe its own storage.
    unsafe fn push(&mut self, v: u64) {
        if self.end != self.cap {
            // SAFETY: there is room before `cap`.
            unsafe {
                self.end.write(v);
                self.end = self.end.add(1);
            }
            return;
        }
        let n = self.len();
        if n == usize::MAX / 16 {
            // SAFETY: throws std::length_error.
            unsafe { throw_length_error(c"vector::_M_realloc_append".as_ptr().cast()) }
        }
        let grown = n + n.max(1);
        let new_cap = if grown < n || grown > usize::MAX / 16 { usize::MAX / 16 } else { grown };
        // SAFETY: `operator new` may throw; the old storage is untouched then.
        unsafe {
            let p = operator_new(new_cap * 8).cast::<u64>();
            p.add(n).write(v);
            if n > 0 {
                core::ptr::copy(self.begin, p, n);
            }
            if !self.begin.is_null() {
                operator_delete(self.begin.cast(), self.cap as usize - self.begin as usize);
            }
            self.begin = p;
            self.end = p.add(n + 1);
            self.cap = p.add(new_cap);
        }
    }
}
impl Drop for TokenVec {
    fn drop(&mut self) {
        if !self.begin.is_null() {
            // SAFETY: the vector owns its storage.
            unsafe { operator_delete(self.begin.cast(), self.cap as usize - self.begin as usize) }
        }
    }
}

/// `CallbackRegistryWithVersion<>::invoke(version)`: the tokens vector is
/// reserved to the map's size; every callback whose expected version is
/// reached runs and its token is recorded, then the tokens are removed.
///
/// # Safety
/// `reg` is a live pending-refresh registry.
unsafe fn invoke_pending(reg: *mut Registry, version: u64) {
    // SAFETY: the registry and its nodes are live.
    unsafe {
        let m = &raw mut (*reg).callbacks;
        let size = (*m).count;
        if size > usize::MAX / 16 {
            throw_length_error(c"vector::reserve".as_ptr().cast());
        }
        let mut tokens = TokenVec { begin: null_mut(), end: null_mut(), cap: null_mut() };
        if size != 0 {
            let p = operator_new(size * 8).cast::<u64>();
            tokens = TokenVec { begin: p, end: p, cap: p.add(size) };
        }
        let header = &raw mut (*m).header;
        let mut n = (*m).header.left;
        while n != header {
            let expected = *(n.cast::<u8>().add(NODE_VERSION) as *const u64);
            if expected <= version {
                impl_call(*node_func(n, VERSION_NODE), core::ptr::null());
                tokens.push(key(n));
            }
            n = rb_increment(n);
        }
        let mut t = tokens.begin;
        while t != tokens.end {
            map_erase(m, *t, VERSION_NODE);
            t = t.add(1);
        }
        drop(tokens);
    }
}

/// `schema_did_change(schema)`: every schema-changed callback runs.
///
/// # Safety
/// `this` is a live `CBindingContext`; `schema` a live `Schema`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_rlm_cbc_schema_did_change(this: *mut u8, schema: *const u8) {
    let c = this.cast::<CBindingContext>();
    // SAFETY: the registry and its nodes are live.
    unsafe {
        let m = &raw mut (*c).schema_changed.callbacks;
        let header = &raw mut (*m).header;
        let mut n = (*m).header.left;
        while n != header {
            impl_call(*node_func(n, FN_NODE), schema);
            n = rb_increment(n);
        }
    }
}

// ---------------------------------------------------------------------------
// Callback tokens
// ---------------------------------------------------------------------------

/// `realm_callback_token`: `WrapC`, the `realm_t*` and the token.
#[repr(C)]
struct CallbackToken {
    vptr: *const u8,
    cookie: u64,
    realm: *mut u8,
    token: u64,
}
const _: () = assert!(size_of::<CallbackToken>() == 0x20);

/// Which registry of the binding context a token belongs to.
#[derive(Clone, Copy)]
enum TokenKind {
    Realm,
    Schema,
    Refresh,
}

/// `~realm_callback_token_*()`: `CBindingContext::get(*m_realm).<registry>().remove(m_token)`.
///
/// # Safety
/// `this` is a live token of `kind`, whose `realm_t` is still live.
unsafe fn token_destroy(this: *mut u8, kind: TokenKind) {
    let t = this.cast::<CallbackToken>();
    let vt: &u8 = match kind {
        // SAFETY: the token vtables are immutable data.
        TokenKind::Realm => unsafe { &VT_TOKEN_REALM },
        // SAFETY: as above.
        TokenKind::Schema => unsafe { &VT_TOKEN_SCHEMA },
        // SAFETY: as above.
        TokenKind::Refresh => unsafe { &VT_TOKEN_REFRESH },
    };
    let vt = vptr(vt);
    // SAFETY: the token and its realm handle are live.
    unsafe {
        (*t).vptr = vt;
        let c = binding_context_of((*t).realm);
        match kind {
            TokenKind::Realm => map_erase(&raw mut (*c).realm_changed.callbacks, (*t).token, FN_NODE),
            TokenKind::Schema => map_erase(&raw mut (*c).schema_changed.callbacks, (*t).token, FN_NODE),
            TokenKind::Refresh => map_erase(&raw mut (*c).pending_refresh.callbacks, (*t).token, VERSION_NODE),
        }
    }
}

macro_rules! token_dtors {
    ($($d1:ident, $d0:ident, $kind:expr;)*) => {$(
        /// # Safety
        /// `this` is a live token of this class.
        #[no_mangle]
        unsafe extern "C" fn $d1(this: *mut u8) {
            // SAFETY: forwarded caller contract.
            unsafe { token_destroy(this, $kind) }
        }
        /// # Safety
        /// `this` is a live, heap token of this class.
        #[no_mangle]
        unsafe extern "C" fn $d0(this: *mut u8) {
            // SAFETY: forwarded caller contract; the block is freed after.
            unsafe {
                token_destroy(this, $kind);
                operator_delete(this, size_of::<CallbackToken>());
            }
        }
    )*};
}

token_dtors! {
    realm_rs_rlm_tok_realm_d1, realm_rs_rlm_tok_realm_d0, TokenKind::Realm;
    realm_rs_rlm_tok_schema_d1, realm_rs_rlm_tok_schema_d0, TokenKind::Schema;
    realm_rs_rlm_tok_refresh_d1, realm_rs_rlm_tok_refresh_d0, TokenKind::Refresh;
}

/// Builds a token in a fresh block: cookie, realm, token, then the vptr.
///
/// # Safety
/// `p` is a fresh 0x20-byte block.
unsafe fn token_init(p: *mut u8, vt: &u8, realm: *mut u8, token: u64) {
    // SAFETY: caller contract.
    unsafe { p.cast::<CallbackToken>().write(CallbackToken { vptr: vptr(vt), cookie: WRAPC_COOKIE, realm, token }) }
}

// ---------------------------------------------------------------------------
// The C API
// ---------------------------------------------------------------------------

/// `realm_version_id_t`.
#[repr(C)]
pub struct VersionIdC {
    version: u64,
    index: u64,
}

/// `bool realm_get_version_id(const realm_t*, bool* out_found, realm_version_id_t* out_version)`
///
/// # Safety
/// `realm` is a live `realm_t`; the out-pointers are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_version_id(realm: *const u8, out_found: *mut bool, out_version: *mut VersionIdC) -> bool {
    wrap_err(|| {
        let mut v = OptVersionId { version: 0, index: 0, engaged: 0 };
        // SAFETY: the handle's Realm is live.
        unsafe { R::current_transaction_version(&mut v, realm_ptr(realm)) };
        let found = v.engaged as u8 != 0;
        let (version, index) = if found { (v.version, v.index) } else { (0, 0) };
        if !out_version.is_null() {
            // SAFETY: caller contract.
            unsafe { out_version.write(VersionIdC { version, index }) };
        }
        if !out_found.is_null() {
            // SAFETY: caller contract.
            unsafe { out_found.write(found) };
        }
        true
    })
}

/// `bool realm_get_num_versions(const realm_t*, uint64_t* out_versions_count)`
///
/// # Safety
/// `realm` is a live `realm_t`; the out-pointer is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_get_num_versions(realm: *const u8, out_versions_count: *mut u64) -> bool {
    wrap_err(|| {
        if !out_versions_count.is_null() {
            // SAFETY: the handle's Realm is live; the out-pointer is writable.
            unsafe { out_versions_count.write(R::get_number_of_versions(realm_ptr(realm))) };
        }
        true
    })
}

/// `const char* realm_get_library_version()`: `REALM_VERSION_STRING`.
#[no_mangle]
pub extern "C" fn realm_get_library_version() -> *const u8 {
    c"14.14.0".as_ptr().cast()
}

/// `void realm_get_library_version_numbers(int*, int*, int*, const char**)`
///
/// # Safety
/// All four pointers are writable.
#[no_mangle]
pub unsafe extern "C" fn realm_get_library_version_numbers(out_major: *mut i32, out_minor: *mut i32, out_patch: *mut i32, out_extra: *mut *const u8) {
    // SAFETY: caller contract.
    unsafe {
        out_major.write(14);
        out_minor.write(14);
        out_patch.write(0);
        out_extra.write(c"".as_ptr().cast());
    }
}

/// A `RealmConfig` temporary on the stack, destroyed on scope exit once built.
#[repr(C, align(16))]
pub(super) struct StackConfig {
    buf: [u64; CONFIG_SIZE / 8],
    pub(super) live: bool,
}
const CONFIG_SIZE: usize = 0x148;
impl StackConfig {
    pub(super) fn new() -> Self {
        StackConfig { buf: [0; CONFIG_SIZE / 8], live: false }
    }
    pub(super) fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for StackConfig {
    fn drop(&mut self) {
        if self.live {
            // SAFETY: the config was constructed in place and not moved.
            unsafe { R::realm_config_d1(self.buf.as_mut_ptr().cast()) }
        }
    }
}

/// A raw pointer with `{}` = null, for `wrap_err`.
struct Ptr(*mut u8);
impl Default for Ptr {
    fn default() -> Self {
        Ptr(null_mut())
    }
}

/// `realm_t* realm_open(const realm_config_t*)`:
/// `new shared_realm{Realm::get_shared_realm(*config)}`: the handle is
/// allocated first, then the by-value config copy is made.
///
/// # Safety
/// `config` is a live `realm_config_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_open(config: *const u8) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: plain allocation.
        let h = unsafe { NewBlock::alloc(size_of::<RealmHandle>()) };
        let mut cfg = StackConfig::new();
        // SAFETY: the RealmConfig base sits after the WrapC of the handle.
        unsafe { R::realm_config_copy_c1(cfg.ptr(), config.add(0x10)) };
        cfg.live = true;
        let mut ret: Sp = [null_mut(); 2];
        // SAFETY: `cfg` is a live config, moved from by the callee.
        unsafe { R::get_shared_realm(&mut ret, cfg.ptr()) };
        let p = h.release();
        // SAFETY: `p` is a fresh handle block; `ret` is owned.
        unsafe { realm_handle_init(p, ret) };
        // `cfg` (self-referential strings) is destroyed in place at scope end.
        Ptr(p)
    })
    .0
}

/// `bool realm_convert_with_config(const realm_t*, const realm_config_t*, bool merge_with_existing)`
///
/// # Safety
/// `realm` is a live `realm_t`, `config` a live `realm_config_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_convert_with_config(realm: *const u8, config: *const u8, merge_with_existing: u32) -> bool {
    wrap_err(|| {
        // SAFETY: both handles are live; the RealmConfig base is at +0x10.
        unsafe { R::convert(realm_ptr(realm), config.add(0x10), merge_with_existing as u8 as u32) };
        true
    })
}

/// `realm_binary_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BinaryC {
    data: *const u8,
    size: usize,
}

/// `bool realm_convert_with_path(const realm_t*, const char* path, realm_binary_t encryption_key, bool merge_with_existing)`:
/// a default `Realm::Config` with the path (`operator=(const char*)`) and,
/// for a non-null key, `encryption_key.assign(data, data + size)`.
///
/// # Safety
/// `realm` is a live `realm_t`; `path` NUL-terminated; a non-null key covers `size` bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_convert_with_path(realm: *const u8, path: *const u8, encryption_key: BinaryC, merge_with_existing: u32) -> bool {
    wrap_err(|| {
        let mut cfg = StackConfig::new();
        let c = cfg.ptr();
        // SAFETY: `c` is a zeroed 0x148-byte buffer, built as `RealmConfig()`.
        unsafe { default_config(c) };
        cfg.live = true;
        // SAFETY: `path` is NUL-terminated.
        let p = unsafe { core::slice::from_raw_parts(path, strlen(path)) };
        // SAFETY: `c + C_PATH` is the config's live, empty path string.
        unsafe { crate::serializer::s_assign(c.add(R::C_PATH), p) };
        if !encryption_key.data.is_null() {
            // SAFETY: the key covers `size` bytes; the vector is empty.
            unsafe { char_vector_assign_fresh(c.add(R::C_ENC_KEY), encryption_key.data, encryption_key.size) };
        }
        // SAFETY: the handle's Realm is live.
        unsafe { R::convert(realm_ptr(realm), c, merge_with_existing as u8 as u32) };
        true
    })
}

/// `RealmConfig()` in a zeroed buffer: empty strings in their local buffers,
/// `schema_version = -1`, `max_number_of_active_versions = -1`,
/// `backup_at_file_format_change` and `automatic_change_notifications` set
/// (`automatically_handle_backlinks_in_migrations` stays false).
///
/// # Safety
/// `c` is a zeroed, writable 0x148-byte buffer.
pub(super) unsafe fn default_config(c: *mut u8) {
    // SAFETY: caller contract.
    unsafe {
        for s in [R::C_PATH, R::C_FIFO] {
            c.add(s).cast::<*mut u8>().write(c.add(s + 16));
        }
        c.add(R::C_SCHEMA_VERSION).cast::<u64>().write(u64::MAX);
        c.add(R::C_MAX_VERSIONS).cast::<u64>().write(u64::MAX);
        c.add(R::C_BACKUP).write(1);
        c.add(R::C_AUTO_NOTIFY).write(1);
    }
}

/// `std::vector<char>::assign(first, first + n)` on an empty vector: storage
/// of exactly `n` bytes when `n` exceeds the (zero) capacity.
///
/// # Safety
/// `v` is an empty `std::vector<char>` with no storage; `src` covers `n` bytes.
pub(super) unsafe fn char_vector_assign_fresh(v: *mut u8, src: *const u8, n: usize) {
    if n == 0 {
        return;
    }
    if n > isize::MAX as usize {
        // SAFETY: throws std::length_error.
        unsafe { throw_length_error(c"cannot create std::vector larger than max_size()".as_ptr().cast()) }
    }
    // SAFETY: `operator new` may throw; the vector is untouched then.
    unsafe {
        let p = operator_new(n);
        core::ptr::copy_nonoverlapping(src, p, n);
        let w = v.cast::<*mut u8>();
        w.write(p);
        w.add(1).write(p.add(n));
        w.add(2).write(p.add(n));
    }
}

/// `bool realm_delete_files(const char* realm_file_path, bool* did_delete_realm)`
///
/// # Safety
/// `realm_file_path` is null (an error) or NUL-terminated; `did_delete_realm` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_delete_files(realm_file_path: *const u8, did_delete_realm: *mut bool) -> bool {
    wrap_err(|| {
        if realm_file_path.is_null() {
            // SAFETY: throws std::logic_error.
            unsafe { throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast()) }
        }
        /// A `std::string` built in place, disposed on scope exit. It holds
        /// a pointer to itself (local buffer), so it is never moved.
        #[repr(C, align(8))]
        struct Str([u64; 4]);
        /// Disposes the string it points at.
        struct Dispose(*mut u8);
        impl Drop for Dispose {
            fn drop(&mut self) {
                // SAFETY: the string was constructed in place and is live.
                unsafe { crate::unicode::std_string_dispose(self.0) }
            }
        }
        let mut s = Str([0; 4]);
        let sp: *mut u8 = s.0.as_mut_ptr().cast();
        // SAFETY: `realm_file_path` is NUL-terminated.
        let bytes = unsafe { core::slice::from_raw_parts(realm_file_path, strlen(realm_file_path)) };
        // SAFETY: builds the string in place; it throws before it owns anything.
        unsafe { crate::unicode::std_string_from_bytes(sp, bytes) };
        let guard = Dispose(sp);
        // SAFETY: `sp` is a live std::string.
        unsafe { R::delete_files(sp, did_delete_realm) };
        drop(guard);
        true
    })
}

/// `realm_t* _realm_from_native_ptr(const void* pshared_ptr, size_t n)`
///
/// # Safety
/// `pshared_ptr` points at a live `shared_ptr<Realm>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn _realm_from_native_ptr(pshared_ptr: *const u8, n: usize) -> *mut u8 {
    check_native_size(n, LINE_FROM_NATIVE);
    // SAFETY: plain allocation.
    let h = unsafe { NewBlock::alloc(size_of::<RealmHandle>()) };
    // SAFETY: caller contract.
    let sp = unsafe { OwnedSp::copy(pshared_ptr.cast()) };
    let p = h.release();
    // SAFETY: `p` is a fresh handle block; the copy's reference moves in.
    unsafe { realm_handle_init(p, sp.take()) };
    p
}

/// `void _realm_get_native_ptr(const realm_t*, void* pshared_ptr, size_t n)`:
/// `*static_cast<SharedRealm*>(pshared_ptr) = *realm`.
///
/// # Safety
/// `realm` is a live `realm_t`; `pshared_ptr` a live `shared_ptr<Realm>`.
#[no_mangle]
pub unsafe extern "C-unwind" fn _realm_get_native_ptr(realm: *const u8, pshared_ptr: *mut u8, n: usize) {
    check_native_size(n, LINE_GET_NATIVE);
    let dst = pshared_ptr.cast::<Sp>();
    // SAFETY: both shared_ptrs are live; copy-assignment semantics.
    unsafe {
        let [p, ctrl] = *realm_sp(realm);
        (*dst)[0] = p;
        let old = (*dst)[1];
        if ctrl != old {
            if !ctrl.is_null() {
                sp_add_ref(ctrl);
            }
            if !old.is_null() {
                sp_release(old);
            }
            (*dst)[1] = ctrl;
        }
    }
}

/// `REALM_ASSERT_RELEASE(n == sizeof(SharedRealm))`
fn check_native_size(n: usize, line: i64) {
    if n != size_of::<Sp>() {
        let mut values = [0usize; 2];
        // SAFETY: both strings are NUL-terminated; an empty value list.
        unsafe {
            crate::terminate::terminate(
                NATIVE_SIZE_ASSERT.as_ptr(),
                REALM_CPP.as_ptr(),
                line,
                (&raw mut values).cast(),
            )
        }
    }
}

/// `bool realm_is_closed(realm_t*)`
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C" fn realm_is_closed(realm: *mut u8) -> bool {
    // SAFETY: the handle's Realm is live.
    unsafe { R::is_closed(realm_ptr(realm)) }
}

/// `bool realm_is_writable(const realm_t*)`
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_is_writable(realm: *const u8) -> bool {
    // SAFETY: the handle's Realm is live.
    unsafe { R::is_in_transaction(realm_ptr(realm)) || R::is_in_async_transaction(realm_ptr(realm)) }
}

macro_rules! realm_call {
    ($($(#[$doc:meta])* $name:ident => $f:path;)*) => {$(
        $(#[$doc])*
        ///
        /// # Safety
        /// `realm` is a live `realm_t`.
        #[no_mangle]
        pub unsafe extern "C-unwind" fn $name(realm: *mut u8) -> bool {
            wrap_err(|| {
                // SAFETY: the handle's Realm is live.
                unsafe { $f(realm_ptr(realm)) };
                true
            })
        }
    )*};
}

realm_call! {
    /// `bool realm_close(realm_t*)`
    realm_close => R::close;
    /// `bool realm_begin_read(realm_t*)`: `read_group()`.
    realm_begin_read => R::read_group;
    /// `bool realm_begin_write(realm_t*)`
    realm_begin_write => W::begin_transaction;
    /// `bool realm_commit(realm_t*)`
    realm_commit => W::commit_transaction;
    /// `bool realm_rollback(realm_t*)`
    realm_rollback => W::cancel_transaction;
}

/// `bool realm_async_begin_write(realm_t*, callback, userdata, userdata_free, bool notify_only, unsigned* transaction_id)`
///
/// # Safety
/// `realm` is a live `realm_t`; `transaction_id` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_async_begin_write(
    realm: *mut u8,
    callback: *const c_void,
    userdata: *mut c_void,
    userdata_free: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
    notify_only: u32,
    transaction_id: *mut u32,
) -> bool {
    let mut cb = Lambda { callback, free_userdata: userdata_free, userdata };
    wrap_err(|| {
        // SAFETY: the vtable is the begin_write lambda's.
        let mut f = unsafe { cb.make_function(&realm_rs_rlm_vt_begin_write) };
        // SAFETY: the handle's Realm is live; `f` is moved from or destroyed after.
        let id = unsafe { W::async_begin_transaction(realm_ptr(realm), &mut f.0, notify_only as u8 as u32) };
        drop(f);
        if !transaction_id.is_null() {
            // SAFETY: caller contract.
            unsafe { transaction_id.write(id) };
        }
        true
    })
}

/// `bool realm_async_commit(realm_t*, callback, userdata, userdata_free, bool allow_grouping, unsigned* transaction_id)`
///
/// # Safety
/// `realm` is a live `realm_t`; `transaction_id` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_async_commit(
    realm: *mut u8,
    callback: *const c_void,
    userdata: *mut c_void,
    userdata_free: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
    allow_grouping: u32,
    transaction_id: *mut u32,
) -> bool {
    let mut cb = Lambda { callback, free_userdata: userdata_free, userdata };
    wrap_err(|| {
        // SAFETY: the vtable is the commit lambda's.
        let mut f = unsafe { cb.make_function(&realm_rs_rlm_vt_commit) };
        // SAFETY: the handle's Realm is live; `f` is moved from or destroyed after.
        let id = unsafe { W::async_commit_transaction(realm_ptr(realm), &mut f.0, allow_grouping as u8 as u32) };
        drop(f);
        if !transaction_id.is_null() {
            // SAFETY: caller contract.
            unsafe { transaction_id.write(id) };
        }
        true
    })
}

/// `bool realm_async_cancel(realm_t*, unsigned int token, bool* cancelled)`
///
/// # Safety
/// `realm` is a live `realm_t`; `cancelled` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_async_cancel(realm: *mut u8, token: u32, cancelled: *mut bool) -> bool {
    wrap_err(|| {
        // SAFETY: the handle's Realm is live.
        let res = unsafe { W::async_cancel_transaction(realm_ptr(realm), token) };
        if !cancelled.is_null() {
            // SAFETY: caller contract.
            unsafe { cancelled.write(res) };
        }
        true
    })
}

/// `realm_callback_token_t* realm_add_realm_changed_callback(realm_t*, callback, userdata, free_userdata)`:
/// the function is built, then the token allocated, then the binding
/// context fetched and the callback added under the next token.
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_add_realm_changed_callback(
    realm: *mut u8,
    callback: *const c_void,
    userdata: *mut c_void,
    free_userdata: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
) -> *mut u8 {
    let mut cb = Lambda { callback, free_userdata, userdata };
    // SAFETY: the vtable is the changed-callback lambda's.
    let mut f = unsafe { cb.make_function(&realm_rs_rlm_vt_changed) };
    // SAFETY: plain allocation.
    let tok = unsafe { NewBlock::alloc(size_of::<CallbackToken>()) };
    // SAFETY: the handle's shared_ptr is live (the by-value temporary).
    let tmp = unsafe { OwnedSp::copy(realm_sp(realm)) };
    // SAFETY: `tmp` holds the Realm.
    let c = unsafe { realm_rs_rlm_cbc_get(&tmp.0) };
    // SAFETY: the context is live.
    let token = unsafe { add_to(&raw mut (*c).realm_changed, &mut f, None) };
    let p = tok.release();
    // SAFETY: `p` is a fresh token block.
    unsafe { token_init(p, &VT_TOKEN_REALM, realm, token) };
    drop(tmp);
    drop(f);
    p
}

/// `CallbackRegistry::add(std::move(f))` / `CallbackRegistryWithVersion::add(version, std::move(f))`:
/// the token is taken first, then the node built and emplaced at the end.
///
/// # Safety
/// `reg` is a live registry whose nodes carry a version iff `version` is some.
unsafe fn add_to(reg: *mut Registry, f: &mut UniqueFunction, version: Option<u64>) -> u64 {
    let kind = if version.is_some() { VERSION_NODE } else { FN_NODE };
    // SAFETY: the registry is live.
    unsafe {
        let token = (*reg).next_token;
        (*reg).next_token = token + 1;
        let n = operator_new(kind.size).cast::<RbNode>();
        n.cast::<u8>().add(NODE_KEY).cast::<u64>().write(token);
        if let Some(v) = version {
            n.cast::<u8>().add(NODE_VERSION).cast::<u64>().write(v);
        }
        node_func(n, kind).write(f.take());
        map_emplace_hint_end(&raw mut (*reg).callbacks, n, kind);
        token
    }
}

/// `realm_refresh_callback_token_t* realm_add_realm_refresh_callback(realm_t*, callback, userdata, userdata_free)`:
/// null (and the callback freed) for a frozen Realm, or when no newer
/// snapshot than the current transaction's version exists.
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_add_realm_refresh_callback(
    realm: *mut u8,
    callback: *const c_void,
    userdata: *mut c_void,
    userdata_free: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
) -> *mut u8 {
    let mut cb = Lambda { callback, free_userdata: userdata_free, userdata };
    // SAFETY: the vtable is the refresh-callback lambda's.
    let mut f = unsafe { cb.make_function(&realm_rs_rlm_vt_refresh) };
    // SAFETY: the handle's Realm is live.
    let r = unsafe { realm_ptr(realm) };
    // SAFETY: as above.
    if unsafe { R::is_frozen(r) } {
        return null_mut();
    }
    // SAFETY: as above.
    let latest = unsafe { R::latest_snapshot_version(r) };
    if latest.engaged as u8 == 0 {
        return null_mut();
    }
    let mut current = OptVersionId { version: 0, index: 0, engaged: 0 };
    // SAFETY: as above.
    unsafe { R::current_transaction_version(&mut current, r) };
    if current.engaged as u8 == 0 || latest.value <= current.version {
        return null_mut();
    }
    // SAFETY: the handle is live.
    let c = unsafe { binding_context_of(realm) };
    // SAFETY: plain allocation.
    let tok = unsafe { NewBlock::alloc(size_of::<CallbackToken>()) };
    // SAFETY: the context is live.
    let token = unsafe { add_to(&raw mut (*c).pending_refresh, &mut f, Some(latest.value)) };
    let p = tok.release();
    // SAFETY: `p` is a fresh token block.
    unsafe { token_init(p, &VT_TOKEN_REFRESH, realm, token) };
    p
}

/// `bool realm_refresh(realm_t*, bool* did_refresh)`
///
/// # Safety
/// `realm` is a live `realm_t`; `did_refresh` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_refresh(realm: *mut u8, did_refresh: *mut bool) -> bool {
    wrap_err(|| {
        // SAFETY: the handle's Realm is live.
        let result = unsafe { W::refresh(realm_ptr(realm)) };
        if !did_refresh.is_null() {
            // SAFETY: caller contract.
            unsafe { did_refresh.write(result) };
        }
        true
    })
}

/// `realm_t* realm_freeze(const realm_t*)`: `new realm_t{p.freeze()}`.
///
/// # Safety
/// `live_realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_freeze(live_realm: *const u8) -> *mut u8 {
    wrap_err(|| {
        // SAFETY: the handle's Realm is live.
        let r = unsafe { realm_ptr(live_realm) };
        // SAFETY: plain allocation.
        let h = unsafe { NewBlock::alloc(size_of::<RealmHandle>()) };
        let mut ret: Sp = [null_mut(); 2];
        // SAFETY: `r` is live.
        unsafe { R::freeze(&mut ret, r) };
        let p = h.release();
        // SAFETY: `p` is a fresh handle block; `ret` is owned.
        unsafe { realm_handle_init(p, ret) };
        Ptr(p)
    })
    .0
}

/// `bool realm_compact(realm_t*, bool* did_compact)`
///
/// # Safety
/// `realm` is a live `realm_t`; `did_compact` null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_compact(realm: *mut u8, did_compact: *mut bool) -> bool {
    wrap_err(|| {
        // SAFETY: the handle's Realm is live.
        let result = unsafe { R::compact(realm_ptr(realm)) };
        if !did_compact.is_null() {
            // SAFETY: caller contract.
            unsafe { did_compact.write(result) };
        }
        true
    })
}

/// `bool realm_remove_table(realm_t*, const char* table_name, bool* table_deleted)`:
/// a table that is part of the schema is refused; on success
/// `*table_deleted` is written unconditionally, as upstream does.
///
/// # Safety
/// `realm` is a live `realm_t`; `table_name` null or NUL-terminated;
/// `table_deleted` writable when a table is removed.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_remove_table(realm: *mut u8, table_name: *const u8, table_deleted: *mut bool) -> bool {
    if !table_deleted.is_null() {
        // SAFETY: caller contract.
        unsafe { table_deleted.write(false) };
    }
    wrap_err(|| {
        let size = if table_name.is_null() {
            0
        } else {
            // SAFETY: a non-null name is NUL-terminated.
            unsafe { strlen(table_name) }
        };
        let name = OsStringData { data: table_name, size };
        // SAFETY: the handle's Realm is live.
        let table = unsafe { table_for_object_type(R::read_group(realm_ptr(realm)), name) };
        let tref = crate::table_ref::TableRefRepr { m_table: table.table, m_instance_version: table.version };
        // SAFETY: a plain TableRef check.
        if unsafe { crate::table_ref::const_table_ref_bool(&tref) } {
            // SAFETY: the Realm is live; its schema vector is at R_SCHEMA.
            unsafe {
                let r = realm_ptr(realm);
                let schema = r.add(R_SCHEMA);
                let end = *(schema.add(8) as *const *const u8);
                if crate::object_store::schema::schema_find_name_const(schema, table_name, size) != end {
                    throw_schema_table();
                }
                let g = R::read_group(r);
                let t = crate::table_ref::table_ref_arrow(&tref);
                let key = *(t.add(crate::abi::layout::Table_m_key) as *const u32);
                crate::group::remove_table_by_key(g, key);
                table_deleted.write(true);
            }
        }
        true
    })
}

/// `throw LogicError(ErrorCodes::InvalidSchemaChange, "Attempt to remove a table that is currently part of the schema")`
///
/// # Safety
/// Throws a C++ exception; the caller's frames are unwind-safe.
unsafe fn throw_schema_table() -> ! {
    use crate::exceptions::LogicError as T;
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: called by the C++ runtime on the thrown LogicError.
        unsafe { T::d1(p) }
    }
    // SAFETY: allocates exception storage; nothing is thrown yet.
    let pe = unsafe { PendingException::new(crate::abi::layout::Exception_SIZE) };
    let msg = b"Attempt to remove a table that is currently part of the schema";
    // SAFETY: `pe` is fresh exception storage of LogicError's size.
    unsafe {
        crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::InvalidSchemaChange, msg.len(), msg.as_ptr());
        pe.throw(T::TI.as_ptr().cast(), d1)
    }
}

/// `realm_t* realm_from_thread_safe_reference(realm_thread_safe_reference_t*, realm_scheduler_t*)`:
/// the reference must be a Realm's; the scheduler (if any) is copied into a
/// local, which is copied again for the by-value argument, and the reference
/// is moved into a by-value `ThreadSafeReference` temporary.
///
/// # Safety
/// `tsr` is null or a live `realm_thread_safe_reference`; `scheduler` null
/// or a live `realm_scheduler_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_from_thread_safe_reference(tsr: *mut u8, scheduler: *mut u8) -> *mut u8 {
    wrap_err(|| {
        let rtsr = if tsr.is_null() {
            null_mut()
        } else {
            // SAFETY: `tsr` is a polymorphic realm_thread_safe_reference.
            unsafe { __dynamic_cast(tsr, &TI_TSR, &TI_REALM_TSR, 0) }
        };
        if rtsr.is_null() {
            // SAFETY: throws inside wrap_err.
            unsafe { throw_tsr_mismatch() }
        }
        let sch = if scheduler.is_null() {
            OwnedSp::null()
        } else {
            // SAFETY: a realm_scheduler_t holds its shared_ptr after the WrapC.
            unsafe { OwnedSp::copy(scheduler.add(0x10).cast()) }
        };
        let mut ret: Sp = [null_mut(); 2];
        {
            // SAFETY: `sch` is live.
            let mut arg = unsafe { OwnedSp::copy(&sch.0) };
            /// The by-value `ThreadSafeReference` temporary.
            struct Tsr(usize);
            impl Drop for Tsr {
                fn drop(&mut self) {
                    // SAFETY: constructed in place below and destroyed once.
                    unsafe { tsr_d1((&raw mut self.0).cast()) }
                }
            }
            let mut t = core::mem::MaybeUninit::<usize>::uninit();
            // SAFETY: the TSR base of the handle is at +0x10; moved from.
            unsafe { tsr_c1_move(t.as_mut_ptr().cast(), rtsr.add(0x10)) };
            // SAFETY: initialised just above (one owning pointer: relocatable).
            let mut t = Tsr(unsafe { t.assume_init() });
            // SAFETY: both temporaries are live; the callee leaves them to us.
            unsafe { R::get_shared_realm_tsr(&mut ret, (&raw mut t.0).cast(), &mut arg.0) };
            drop(t);
            drop(arg);
        }
        let realm = OwnedSp(ret);
        // SAFETY: plain allocation.
        let h = unsafe { NewBlock::alloc(size_of::<RealmHandle>()) };
        let p = h.release();
        // SAFETY: `p` is a fresh handle block; the Realm's reference moves in.
        unsafe { realm_handle_init(p, realm.take()) };
        drop(sch);
        Ptr(p)
    })
    .0
}

/// `realm_callback_token_t* realm_add_schema_changed_callback(realm_t*, callback, userdata, free_userdata)`
/// (schema.cpp): as for the realm-changed callbacks, in the schema-changed
/// registry.
///
/// # Safety
/// `realm` is a live `realm_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_add_schema_changed_callback(
    realm: *mut u8,
    callback: *const c_void,
    userdata: *mut c_void,
    free_userdata: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
) -> *mut u8 {
    let mut cb = Lambda { callback, free_userdata, userdata };
    // SAFETY: the vtable is the schema-callback lambda's.
    let mut f = unsafe { cb.make_function(&realm_rs_rlm_vt_schema) };
    // SAFETY: plain allocation.
    let tok = unsafe { NewBlock::alloc(size_of::<CallbackToken>()) };
    // SAFETY: the handle's shared_ptr is live (the by-value temporary).
    let tmp = unsafe { OwnedSp::copy(realm_sp(realm)) };
    // SAFETY: `tmp` holds the Realm.
    let c = unsafe { realm_rs_rlm_cbc_get(&tmp.0) };
    // SAFETY: the context is live.
    let token = unsafe { add_to(&raw mut (*c).schema_changed, &mut f, None) };
    let p = tok.release();
    // SAFETY: `p` is a fresh token block.
    unsafe { token_init(p, &VT_TOKEN_SCHEMA, realm, token) };
    drop(tmp);
    drop(f);
    p
}
