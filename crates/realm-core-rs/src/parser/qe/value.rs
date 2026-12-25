//! `Value<T>`: the Subexpr vptr at 0, `ValueBase` at 8 and the optional
//! comparison type at 225, for every `T` (the layout of `Value<int64_t>`,
//! which query_expression.rs mirrors). Only `value_to_string` depends on `T`.

use super::elem::{value_to_string, Elem};
use crate::query_engine::{rd, wr, LocalString, StringGuard};
use crate::query_expression::{
    describe_expression_type, vb_assign, vb_at, vb_dealloc, vb_default, vb_first, vb_from_list, vb_size, NewGuard,
    QV_SIZE, VAL_BASE, VAL_CMP, VAL_SIZE,
};
use crate::serializer::{s_append, s_bytes, s_move_construct};
use crate::unicode::std_string_from_bytes;

#[inline]
unsafe fn vb(this: *const u8) -> *mut u8 {
    this.add(VAL_BASE) as *mut u8
}

/// `Value<T>::~Value()`
pub(crate) unsafe fn d1(this: *mut u8) {
    vb_dealloc(vb(this));
}
/// The deleting destructor.
pub(crate) unsafe fn d0(this: *mut u8) {
    vb_dealloc(vb(this));
    crate::cxx::operator_delete(this, VAL_SIZE);
}
pub(crate) unsafe fn has_multiple_values(this: *const u8) -> bool {
    vb_from_list(vb(this))
}
pub(crate) unsafe fn has_single_value(this: *const u8) -> bool {
    vb_size(vb(this)) == 1
}
pub(crate) unsafe fn get_comparison_type(this: *const u8) -> u16 {
    rd(this, VAL_CMP)
}
/// `Mixed get_mixed() const`: the first value.
pub(crate) unsafe fn get_mixed(ret: *mut u8, this: *const u8) -> *mut u8 {
    core::ptr::copy_nonoverlapping(vb_first(vb(this)), ret, QV_SIZE);
    ret
}
/// `evaluate(Index&, ValueBase& destination)`: `destination = *this`.
pub(crate) unsafe fn evaluate(this: *mut u8, dest: *mut u8) {
    vb_assign(dest, vb(this));
}
/// `Value<T>(const Value<T>&)` into fresh storage `p` with vptr `vptr`.
pub(crate) unsafe fn copy_construct(p: *mut u8, this: *const u8, vptr: *const u8) {
    // ValueBase(const ValueBase&): default members, then operator=.
    vb_default(p.add(VAL_BASE));
    vb_assign(p.add(VAL_BASE), vb(this));
    wr::<*const u8>(p, 0, vptr);
    wr::<u16>(p, VAL_CMP, rd(this, VAL_CMP));
}
/// `clone()` / `make_subexpr<Value<T>>(*this)`: `new Value<T>(*this)`.
pub(crate) unsafe fn clone(ret: *mut *mut u8, this: *const u8, vptr: *const u8) -> *mut *mut u8 {
    let g = NewGuard::new(VAL_SIZE);
    copy_construct(g.p, this, vptr);
    *ret = g.release();
    ret
}

/// `std::string description(SerialisationState&) const`
pub(crate) unsafe fn description<T: Elem>(ret: *mut u8, this: *const u8, state: *mut u8) -> *mut u8 {
    let v = vb(this);
    let sz = vb_size(v);
    if vb_from_list(v) {
        let mut desc = LocalString::new();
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
    } else if sz == 1 {
        value_to_string::<T>(ret, vb_at(v, 0), state);
    } else {
        std_string_from_bytes(ret, b"");
    }
    ret
}
