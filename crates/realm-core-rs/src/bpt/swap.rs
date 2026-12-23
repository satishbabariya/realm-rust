//! `BPlusTree<T>::swap` for the element types whose values point into the
//! leaf: the values are copied into `std::string`s first, because the first
//! `set` may move the second value's bytes.

use super::*;
use crate::db::LocalString;

/// `if constexpr (StringData || BinaryData)`: two `SwapBuffer`s
/// (`std::string val(v.data(), v.size()); bool n = v.is_null();`), destroyed
/// in reverse order after both `set`s.
pub(crate) unsafe fn swap_bytes<E: Bpt<V = Str>>(this: *mut u8, a: usize, b: usize) {
    unsafe fn buffer(v: Str) -> (LocalString, bool) {
        let bytes: &[u8] = if v.size == 0 { &[] } else { core::slice::from_raw_parts(v.data, v.size) };
        (LocalString::from_bytes(bytes), v.data.is_null())
    }
    unsafe fn value(s: &mut (LocalString, bool)) -> Str {
        if s.1 {
            return Str { data: core::ptr::null(), size: 0 };
        }
        let p = s.0.ptr();
        Str { data: rd(p, 0), size: rd(p, 8) }
    }
    let mut tmp1 = buffer(get::<E>(this, a));
    let mut tmp2 = buffer(get::<E>(this, b));
    set::<E>(this, a, value(&mut tmp2));
    set::<E>(this, b, value(&mut tmp1));
    drop(tmp2);
    drop(tmp1);
}

/// `if constexpr (Mixed)`: string and binary values are moved into local
/// buffers with `Mixed::use_buffer`.
pub(crate) unsafe fn swap_mixed(this: *mut u8, a: usize, b: usize) {
    let mut buf1 = LocalString::from_bytes(&[]);
    let mut buf2 = LocalString::from_bytes(&[]);
    let mut tmp1 = get::<MixE>(this, a);
    let mut tmp2 = get::<MixE>(this, b);
    let is_bytes = |m: &M| m.m_type == (L::DataType_String + 1) as u32 || m.m_type == (L::DataType_Binary + 1) as u32;
    if is_bytes(&tmp1) {
        crate::mixed::use_buffer((&raw mut tmp1).cast(), buf1.ptr());
    }
    if is_bytes(&tmp2) {
        crate::mixed::use_buffer((&raw mut tmp2).cast(), buf2.ptr());
    }
    set::<MixE>(this, a, tmp2);
    set::<MixE>(this, b, tmp1);
    drop(buf2);
    drop(buf1);
}
