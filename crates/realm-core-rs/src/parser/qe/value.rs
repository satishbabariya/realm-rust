//! `Value<T>`: the Subexpr vptr at 0, `ValueBase` at 8 and the optional
//! comparison type at 225, for every `T` (the layout of `Value<int64_t>`,
//! which query_expression.rs mirrors). Only `value_to_string` depends on `T`.
//!
//! ## Pointer terms
//!
//! A *constructed* `Value<T>` is a C++ object of that layout (built by the
//! C++ or by [`copy_construct`]) that is not destroyed; its `ValueBase` is
//! constructed. *Value storage* is writable, 8-byte aligned, `VAL_SIZE`-byte
//! memory holding nothing to destroy.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::elem::{value_to_string, Elem};
use crate::query_engine::{rd, wr, LocalString, StringGuard};
use crate::query_expression::{
    describe_expression_type, vb_assign, vb_at, vb_dealloc, vb_default, vb_first, vb_from_list, vb_size, NewGuard,
    QV_SIZE, VAL_BASE, VAL_CMP, VAL_SIZE,
};
use crate::serializer::{s_append, s_bytes, s_move_construct};
use crate::unicode::std_string_from_bytes;

/// The `ValueBase` of the `Value<T>` at `this` (address arithmetic only).
#[inline]
fn vb(this: *const u8) -> *mut u8 {
    this.wrapping_add(VAL_BASE).cast_mut()
}

/// `Value<T>::~Value()`
///
/// # Safety
///
/// `this` is a constructed `Value<T>`, not used again.
pub(crate) unsafe fn d1(this: *mut u8) {
    // SAFETY: the caller guarantees a constructed value.
    unsafe { vb_dealloc(vb(this)) };
}
/// The deleting destructor.
///
/// # Safety
///
/// `this` is a constructed `Value<T>` in its own `new` block, not used again.
pub(crate) unsafe fn d0(this: *mut u8) {
    // SAFETY: the caller guarantees a constructed value in a `VAL_SIZE` block.
    unsafe {
        vb_dealloc(vb(this));
        crate::cxx::operator_delete(this, VAL_SIZE);
    }
}
/// # Safety
///
/// `this` is a constructed `Value<T>`.
pub(crate) unsafe fn has_multiple_values(this: *const u8) -> bool {
    // SAFETY: the caller guarantees a constructed value.
    unsafe { vb_from_list(vb(this)) }
}
/// # Safety
///
/// `this` is a constructed `Value<T>`.
pub(crate) unsafe fn has_single_value(this: *const u8) -> bool {
    // SAFETY: the caller guarantees a constructed value.
    unsafe { vb_size(vb(this)) == 1 }
}
/// # Safety
///
/// `this` is a constructed `Value<T>`.
pub(crate) unsafe fn get_comparison_type(this: *const u8) -> u16 {
    // SAFETY: the caller guarantees a constructed value, whose comparison
    // type is at `VAL_CMP`.
    unsafe { rd(this, VAL_CMP) }
}
/// `Mixed get_mixed() const`: the first value.
///
/// # Safety
///
/// `this` is a constructed `Value<T>` holding at least one value, and `ret`
/// is writable `Mixed` storage.
pub(crate) unsafe fn get_mixed(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees both; the first value is `QV_SIZE` bytes.
    unsafe { core::ptr::copy_nonoverlapping(vb_first(vb(this)), ret, QV_SIZE) };
    ret
}
/// `evaluate(Index&, ValueBase& destination)`: `destination = *this`.
///
/// # Safety
///
/// `this` is a constructed `Value<T>` and `dest` a different constructed
/// `ValueBase` that nothing else accesses.
pub(crate) unsafe fn evaluate(this: *mut u8, dest: *mut u8) {
    // SAFETY: the caller guarantees both.
    unsafe { vb_assign(dest, vb(this)) };
}
/// `Value<T>(const Value<T>&)` into value storage `p` with vptr `vptr`.
///
/// # Safety
///
/// `p` is value storage, `this` a constructed `Value<T>`, and `vptr` the
/// vtable address point of the copy's class.
pub(crate) unsafe fn copy_construct(p: *mut u8, this: *const u8, vptr: *const u8) {
    // ValueBase(const ValueBase&): default members, then operator=.
    // SAFETY: the caller guarantees the storage and the source; the base is
    // constructed before it is assigned, then the vptr and comparison type
    // complete the object.
    unsafe {
        vb_default(vb(p));
        vb_assign(vb(p), vb(this));
        wr::<*const u8>(p, 0, vptr);
        wr::<u16>(p, VAL_CMP, rd(this, VAL_CMP));
    }
}
/// `clone()` / `make_subexpr<Value<T>>(*this)`: `new Value<T>(*this)`.
///
/// # Safety
///
/// As [`copy_construct`] for `this` and `vptr`; `ret` is writable.
pub(crate) unsafe fn clone(ret: *mut *mut u8, this: *const u8, vptr: *const u8) -> *mut *mut u8 {
    // SAFETY: a fresh `VAL_SIZE` block (freed if the copy throws) is value
    // storage; the caller guarantees the rest.
    unsafe {
        let g = NewGuard::new(VAL_SIZE);
        copy_construct(g.p, this, vptr);
        *ret = g.release();
    }
    ret
}

/// `std::string description(SerialisationState&) const`
///
/// # Safety
///
/// `ret` is free `std::string` storage, `this` a constructed `Value<T>` and
/// `state` a live `SerialisationState`.
pub(crate) unsafe fn description<T: Elem>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let v = vb(this);
    // SAFETY: the caller guarantees a constructed value.
    let (from_list, sz) = unsafe { (vb_from_list(v), vb_size(v)) };
    if from_list {
        let mut desc = LocalString::new();
        // SAFETY: `desc` is free local string storage, constructed here and
        // destroyed by its guard; each element string likewise; values
        // `i < sz` are in range; the result is moved into `ret`.
        unsafe {
            describe_expression_type(desc.ptr(), state, rd::<u16>(this, VAL_CMP) as u32);
            let dg = StringGuard(desc.ptr());
            s_append(desc.ptr(), b"{");
            for i in 0..sz {
                if i != 0 {
                    s_append(desc.ptr(), b", ");
                }
                let mut s = LocalString::new();
                value_to_string::<T>(s.ptr(), vb_at(v, i), state);
                let sg = StringGuard(s.ptr());
                s_append(desc.ptr(), s_bytes(s.ptr()));
                drop(sg);
            }
            s_append(desc.ptr(), b"}");
            s_move_construct(ret, desc.ptr());
            drop(dg);
        }
    } else if sz == 1 {
        // SAFETY: value 0 is in range; the caller guarantees `ret` and `state`.
        unsafe { value_to_string::<T>(ret, vb_at(v, 0), state) };
    } else {
        // SAFETY: the caller guarantees `ret` is free string storage.
        unsafe { std_string_from_bytes(ret, b"") };
    }
    ret
}
