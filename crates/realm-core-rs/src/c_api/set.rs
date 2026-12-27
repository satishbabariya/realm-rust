//! `object-store/c_api/set.cpp`: the `realm_set_*` entry points.
//!
//! `realm_set` (`c_api/types.hpp`) is `WrapC` + `object_store::Set`, 0x60
//! bytes: vptr, the `WrapC` cookie, then the `Set` (0x50 bytes) whose own
//! vptr at 0x10 is the secondary address point of `vtable for realm_set`
//! (+0x50). That vtable, its typeinfo and the nested
//! `realm_set::thread_safe_reference` class are also emitted (weakly) by
//! object.o, so they stay weak references here: they are linked whenever
//! anything able to create a `realm_set` is, and a weak reference never
//! pulls object.o into a link. Their addresses are read through data words
//! so a missing definition reads as null instead of being assumed non-null.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::conversion::{check_value_assignable, from_capi, to_capi, RealmValue};
use super::wrap_err;
use crate::collection_parent::M;
use crate::cxx::operator_new;
use crate::object_store::collection::{collection_is_valid, collection_size, collection_verify_attached};
use crate::object_store::set::{
    set_c1_move, set_d2, set_delete_all, set_find_any, set_freeze, set_get_any, set_insert_any, set_remove_all,
    set_remove_any,
};
use crate::terminate::terminate;

const WRAPC_COOKIE: u64 = 0xdead_beef_dead_beef;
/// `sizeof(realm_set)`, the `Set` subobject, its secondary vptr's offset
/// into `vtable for realm_set` from the primary address point.
const WRAPPER_SIZE: usize = 0x60;
const W_COOKIE: usize = 0x08;
const W_SET: usize = 0x10;
const SET_SIZE: usize = 0x50;
const VT_SECONDARY: usize = 0x40;
const _: () = assert!(W_SET + SET_SIZE == WRAPPER_SIZE);
/// `realm_t`: `WrapC`, then its `shared_ptr<Realm>`.
const REALM_SP: usize = 0x10;
/// `realm_set::thread_safe_reference`: `realm_thread_safe_reference`
/// (vptr, cookie), then its `ThreadSafeReference` base.
const TSR_BASE: usize = 0x10;

core::arch::global_asm!(
    r#"
    .weak _ZTV9realm_set
    .weak _ZTI27realm_thread_safe_reference
    .weak _ZTIN9realm_set21thread_safe_referenceE
    .section .data.rel.ro.realm_rs_capi_set_refs,"aw"
    .p2align 3
    .globl realm_rs_capi_set_refs
    .hidden realm_rs_capi_set_refs
realm_rs_capi_set_refs:
    .quad _ZTV9realm_set
    .quad _ZTI27realm_thread_safe_reference
    .quad _ZTIN9realm_set21thread_safe_referenceE
    .text
"#,
    options(att_syntax)
);

crate::cxx::try_catch_type!(realm_rs_capi_set_catch_not_nullable, "_ZTIN5realm11NotNullableE");
crate::cxx::try_catch_type!(realm_rs_capi_set_catch_type_mismatch, "_ZTIN5realm20PropertyTypeMismatchE");
crate::cxx::try_catch_type!(realm_rs_capi_set_catch_no_such_table, "_ZTIN5realm11NoSuchTableE");
crate::cxx::try_catch_type!(realm_rs_capi_set_catch_key_not_found, "_ZTIN5realm11KeyNotFoundE");

type Catcher = unsafe extern "C-unwind" fn(unsafe extern "C-unwind" fn(*mut u8), *mut u8) -> bool;

extern "C-unwind" {
    static realm_rs_capi_set_refs: [*const u8; 3];
    fn realm_rs_capi_set_catch_not_nullable(f: unsafe extern "C-unwind" fn(*mut u8), d: *mut u8) -> bool;
    fn realm_rs_capi_set_catch_type_mismatch(f: unsafe extern "C-unwind" fn(*mut u8), d: *mut u8) -> bool;
    fn realm_rs_capi_set_catch_no_such_table(f: unsafe extern "C-unwind" fn(*mut u8), d: *mut u8) -> bool;
    fn realm_rs_capi_set_catch_key_not_found(f: unsafe extern "C-unwind" fn(*mut u8), d: *mut u8) -> bool;

    #[link_name = "_ZN5realm19ThreadSafeReference7resolveINS_12object_store3SetEEET_RKSt10shared_ptrINS_5RealmEE"]
    fn tsr_resolve_set(ret: *mut u8, this: *mut u8, realm: *const u8) -> *mut u8;
}

extern "C" {
    fn __dynamic_cast(src: *const u8, src_ti: *const u8, dst_ti: *const u8, hint: isize) -> *mut u8;
}

const SET_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/set.cpp\0");

/// `try { f(); } catch (const A&) { return true; } catch (const B&) { return true; }`
/// as two nested single-clause helpers (A and B are unrelated, so the
/// nesting order cannot change which one matches).
///
/// # Safety
/// `outer` and `inner` are catch helpers made by `try_catch_type!`: they
/// call their function with their data pointer inside one catch clause.
unsafe fn try_catch2<F: FnOnce()>(outer: Catcher, inner: Catcher, f: F) -> bool {
    /// Takes and runs the closure.
    ///
    /// # Safety
    /// `d` points to a live `Option<F>`.
    unsafe extern "C-unwind" fn run<F: FnOnce()>(d: *mut u8) {
        // SAFETY: the caller guarantees `d`.
        let f = unsafe { (*(d as *mut Option<F>)).take() }.unwrap();
        f()
    }
    /// Runs `run` under the inner catcher and records whether it caught.
    ///
    /// # Safety
    /// `d` points to a live `(Catcher, Option<F>, bool)` whose catcher is a
    /// `try_catch_type!` helper.
    unsafe extern "C-unwind" fn run_inner<F: FnOnce()>(d: *mut u8) {
        // SAFETY: the caller guarantees `d`.
        let s = unsafe { &mut *(d as *mut (Catcher, Option<F>, bool)) };
        let mut f = s.1.take();
        // SAFETY: the catcher is a `try_catch_type!` helper; `run` gets a
        // live `Option<F>`.
        s.2 = unsafe { (s.0)(run::<F>, (&raw mut f).cast()) };
    }
    let mut slot: (Catcher, Option<F>, bool) = (inner, Some(f), false);
    // SAFETY: the caller guarantees `outer`; `slot` lives across the call.
    let outer_caught = unsafe { outer(run_inner::<F>, (&raw mut slot).cast()) };
    outer_caught || slot.2
}

/// `catch (const NotNullable&)` / `catch (const PropertyTypeMismatch&)`
/// around `check_value_assignable(*set, val)`: `true` if it threw either.
///
/// # Safety
/// `set` points to a live `object_store::Set`.
unsafe fn assignable_or_caught(set: *const u8, val: &M) -> bool {
    // SAFETY: both catchers come from `try_catch_type!`; the caller
    // guarantees `set`.
    unsafe {
        try_catch2(realm_rs_capi_set_catch_type_mismatch, realm_rs_capi_set_catch_not_nullable, || {
            check_value_assignable(set, val)
        })
    }
}

/// The `Set` inside the `realm_set_t` at `set` (address only).
#[inline]
fn obj(set: *const u8) -> *mut u8 {
    set.wrapping_add(W_SET) as *mut u8
}

/// A stack `object_store::Set`, destroyed with the scope (moved-from ones
/// included, as in the oracle).
#[repr(C, align(8))]
struct StackSet {
    buf: [u8; SET_SIZE],
    live: bool,
}
impl StackSet {
    fn new() -> Self {
        StackSet { buf: [0; SET_SIZE], live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr()
    }
}
impl Drop for StackSet {
    fn drop(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: `live` means `buf` holds a constructed `Set`.
            unsafe { set_d2(self.buf.as_mut_ptr()) }
        }
    }
}

/// `new realm_set_t{std::move(set)}`: the wrapper is allocated first, then
/// the by-value constructor argument is move-constructed from `set`, then
/// the base from the argument, which is destroyed afterwards.
///
/// # Safety
/// `set` is live, and `vtable for realm_set` is in the link.
unsafe fn new_wrapper(set: &mut StackSet) -> *mut u8 {
    // SAFETY: a plain `operator new` call.
    let p = unsafe { operator_new(WRAPPER_SIZE) };
    let mut arg = StackSet::new();
    // SAFETY: `set` is live (caller); `arg` is uninitialized storage.
    unsafe { set_c1_move(arg.ptr(), set.ptr()) };
    arg.live = true;
    // SAFETY: `p` is a fresh WRAPPER_SIZE block; the cookie and the `Set`
    // fit in it, and `arg` is live.
    unsafe {
        *(p.add(W_COOKIE) as *mut u64) = WRAPC_COOKIE;
        set_c1_move(p.add(W_SET), arg.ptr());
    }
    // SAFETY: a static data word, read once.
    let vt = unsafe { realm_rs_capi_set_refs[0] };
    // SAFETY: both vptr words are inside the fresh block.
    unsafe {
        *(p as *mut *const u8) = vt.wrapping_add(0x10);
        *(p.add(W_SET) as *mut *const u8) = vt.wrapping_add(0x10 + VT_SECONDARY);
    }
    drop(arg);
    p
}

/// `throw LogicError{ErrorCodes::IllegalOperation, "Thread safe reference type mismatch"}`
#[cold]
pub(super) fn throw_tsr_mismatch() -> ! {
    use crate::exceptions::LogicError as T;
    /// The thrown object's destructor.
    ///
    /// # Safety
    /// `p` points to a live `LogicError`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: the caller guarantees `p`.
        unsafe { T::d1(p) }
    }
    let pe = crate::cxx::PendingException::new(crate::abi::layout::Exception_SIZE);
    let msg = b"Thread safe reference type mismatch";
    // SAFETY: `pe` holds room for a `LogicError`; `msg` is `len` bytes.
    unsafe {
        crate::exceptions::logic_error_c1(pe.ptr(), crate::error_codes::code::IllegalOperation, msg.len(), msg.as_ptr());
    }
    // SAFETY: `pe` now holds a constructed `LogicError` with that typeinfo
    // and destructor.
    unsafe { pe.throw(T::TI.as_ptr().cast(), d1) }
}

/// A raw pointer with `{}` = null, for `wrap_err`.
pub(super) struct Ptr(pub(super) *mut u8);
impl Default for Ptr {
    fn default() -> Self {
        Ptr(core::ptr::null_mut())
    }
}

/// `bool realm_set_size(const realm_set_t*, size_t* out_size)`
///
/// # Safety
/// `set` points to a live `realm_set_t`; `out_size` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_size(set: *const u8, out_size: *mut usize) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        let size = collection_size(obj(set));
        if !out_size.is_null() {
            *out_size = size;
        }
        true
    })
}

/// `bool realm_set_get_property(const realm_set_t*, realm_property_info_t*)`:
/// `REALM_TERMINATE("Not implemented yet")`.
#[no_mangle]
pub extern "C-unwind" fn realm_set_get_property(_set: *const u8, _out: *mut u8) -> bool {
    let mut none = [0usize; 2];
    // SAFETY: the message and file name are NUL-terminated.
    unsafe { terminate(b"Not implemented yet\0".as_ptr(), SET_CPP.as_ptr(), 19, &mut none) }
}

/// `bool realm_set_get(const realm_set_t*, size_t index, realm_value_t* out_value)`
///
/// # Safety
/// `set` points to a live `realm_set_t`; `out_value` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_get(set: *const u8, index: usize, out_value: *mut RealmValue) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        collection_verify_attached(obj(set));
        let mut val = M::NULL;
        set_get_any(&mut val, obj(set), index);
        if !out_value.is_null() {
            *out_value = to_capi(&val);
        }
        true
    })
}

/// `bool realm_set_find(const realm_set_t*, realm_value_t, size_t* out_index, bool* out_found)`:
/// a value the set cannot hold (wrong type, null in a non-nullable set) is
/// simply not found.
///
/// # Safety
/// `set` points to a live `realm_set_t`; `value` is a valid `realm_value_t`; the out pointers are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_find(
    set: *const u8,
    value: RealmValue,
    out_index: *mut usize,
    out_found: *mut bool,
) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        collection_verify_attached(obj(set));
        let val = from_capi(value);
        if assignable_or_caught(obj(set), &val) {
            if !out_index.is_null() {
                *out_index = usize::MAX;
            }
            if !out_found.is_null() {
                *out_found = false;
            }
            return true;
        }
        let index = set_find_any(obj(set), val);
        if !out_index.is_null() {
            *out_index = index;
        }
        if !out_found.is_null() {
            *out_found = index < collection_size(obj(set));
        }
        true
    })
}

/// `bool realm_set_insert(realm_set_t*, realm_value_t, size_t* out_index, bool* out_inserted)`
///
/// # Safety
/// `set` points to a live `realm_set_t`; `value` is a valid `realm_value_t`; the out pointers are null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_insert(
    set: *mut u8,
    value: RealmValue,
    out_index: *mut usize,
    out_inserted: *mut bool,
) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        let val = from_capi(value);
        check_value_assignable(obj(set), &val);
        let r = set_insert_any(obj(set), val);
        if !out_index.is_null() {
            *out_index = r.ndx;
        }
        if !out_inserted.is_null() {
            *out_inserted = r.ok;
        }
        true
    })
}

/// `bool realm_set_erase(realm_set_t*, realm_value_t, bool* out_erased)`
///
/// # Safety
/// `set` points to a live `realm_set_t`; `value` is a valid `realm_value_t`; `out_erased` is null or writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_erase(set: *mut u8, value: RealmValue, out_erased: *mut bool) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        let val = from_capi(value);
        if assignable_or_caught(obj(set), &val) {
            if !out_erased.is_null() {
                *out_erased = false;
            }
            return true;
        }
        let r = set_remove_any(obj(set), val);
        if !out_erased.is_null() {
            *out_erased = r.ok;
        }
        true
    })
}

/// `bool realm_set_clear(realm_set_t*)`: `Set::remove_all()`.
///
/// # Safety
/// `set` points to a live `realm_set_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_clear(set: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        set_remove_all(obj(set));
        true
    })
}

/// `bool realm_set_remove_all(realm_set_t*)`: `Set::delete_all()`.
///
/// # Safety
/// `set` points to a live `realm_set_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_remove_all(set: *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        set_delete_all(obj(set));
        true
    })
}

/// `realm_set_t* realm_set_from_thread_safe_reference(const realm_t*, realm_thread_safe_reference_t*)`
///
/// # Safety
/// `realm` points to a live `realm_t`; `tsr` is null or points to a live `realm_thread_safe_reference_t`.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_from_thread_safe_reference(realm: *const u8, tsr: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        let [_, ti_src, ti_dst] = realm_rs_capi_set_refs;
        // dynamic_cast<realm_set::thread_safe_reference*>(tsr); without the
        // class's typeinfo in the link no such object can exist.
        let stsr = if tsr.is_null() || ti_dst.is_null() { core::ptr::null_mut() } else { __dynamic_cast(tsr, ti_src, ti_dst, 0) };
        if stsr.is_null() {
            throw_tsr_mismatch();
        }
        let mut set = StackSet::new();
        tsr_resolve_set(set.ptr(), stsr.add(TSR_BASE), realm.add(REALM_SP));
        set.live = true;
        Ptr(new_wrapper(&mut set))
    })
    .0
}

/// `try { f(); } catch (NoSuchTable&) {...} catch (KeyNotFound&) {...}`, the
/// clauses of every `realm_*_resolve_in`: `true` if `f` threw either.
pub(super) fn catch_resolve_errors<F: FnOnce()>(f: F) -> bool {
    // SAFETY: both catchers come from `try_catch_type!`.
    unsafe { try_catch2(realm_rs_capi_set_catch_key_not_found, realm_rs_capi_set_catch_no_such_table, f) }
}

/// `bool realm_set_resolve_in(const realm_set_t*, const realm_t*, realm_set_t** resolved)`:
/// `NoSuchTable` and `KeyNotFound` resolve to null.
///
/// # Safety
/// `from_set` points to a live `realm_set_t`, `target_realm` to a live `realm_t`, and `resolved` is writable.
#[no_mangle]
pub unsafe extern "C-unwind" fn realm_set_resolve_in(from_set: *const u8, target_realm: *const u8, resolved: *mut *mut u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    wrap_err(|| unsafe {
        let caught = catch_resolve_errors(|| {
            let mut frozen = StackSet::new();
            set_freeze(frozen.ptr(), obj(from_set), target_realm.add(REALM_SP) as *const [usize; 2]);
            frozen.live = true;
            if collection_is_valid(frozen.ptr()) {
                *resolved = new_wrapper(&mut frozen);
            } else {
                *resolved = core::ptr::null_mut();
            }
        });
        if caught {
            *resolved = core::ptr::null_mut();
        }
        true
    })
}

/// `bool realm_set_is_valid(const realm_set_t*)`
#[no_mangle]
///
/// # Safety
/// `set` is null or points to a live `realm_set_t`.
pub unsafe extern "C-unwind" fn realm_set_is_valid(set: *const u8) -> bool {
    if set.is_null() {
        return false;
    }
    // SAFETY: the caller guarantees a live wrapper.
    unsafe { collection_is_valid(obj(set)) }
}
