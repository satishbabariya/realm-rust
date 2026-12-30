//! Element-type markers for the expression templates (`T` in `Value<T>`,
//! `Columns<T>`, ...). Each marker carries what the templates do differently
//! per type.
//!
//! A `QueryValue` is a 24-byte `Mixed`: `m_type` (the `DataType` plus one, 0
//! for null) at 0 and the payload union at 8.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::CxxObj;
use crate::query_engine::{rd, LocalString};
use crate::query_expression::{print_value_int, MT_NULL, MT_TYPED_LINK};
use crate::serializer::{
    print_value_binary, print_value_bool, print_value_double, print_value_float, print_value_null,
    print_value_obj_key, print_value_obj_link, print_value_object_id, print_value_string, print_value_timestamp,
    print_value_type_of_value, print_value_uuid,
};
use crate::table_ref::{const_table_ref_arrow, const_table_ref_bool, TableRefRepr};
use crate::to_string::{
    destroy_stringstream, ostream_insert, release_stringstream_buf, stringstream_ctor, stringstream_str, Ostream,
    STRINGSTREAM_WORDS,
};
use crate::unicode::std_string_from_bytes;

const _: () = assert!(L::Mixed_SIZE == 24 && L::SerialisationState_group == 24);
const _: () = assert!(L::SerialisationState_target_table == 32);

use crate::geospatial::geospatial_ostream_insert as ostream_insert_geospatial;
use crate::query_value::{ctor_attributes_c1, TypeOfValue};

/// `os << mixed`.
///
/// # Safety
///
/// `os` is a live ostream and `m` a constructed `Mixed`.
unsafe fn ostream_insert_mixed(os: *mut Ostream, m: *const u8) {
    // SAFETY: the caller's contract.
    unsafe { crate::mixed::ostream_mixed(os, m.cast()) };
}

/// What `Value<T>` needs from its element type.
pub(crate) trait Elem {
    /// `Value<T>::value_to_string(ndx, state)` for a non-null value `v`.
    ///
    /// # Safety
    ///
    /// `ret` is writable `std::string` storage, `v` a non-null `QueryValue`
    /// holding this element type and `state` a live `SerialisationState`.
    unsafe fn print(ret: *mut u8, v: *const u8, state: *mut u8);
}

/// `print_value<T>(value)`'s generic form: `std::stringstream ss; ss <<
/// value; return ss.str();`. `insert` writes the value into the ostream;
/// `before` runs between the stringstream's construction and the insert
/// (where the argument expression was already evaluated, it is a no-op).
///
/// # Safety
///
/// `ret` is writable `std::string` storage.
unsafe fn print_via_stringstream(ret: *mut u8, insert: impl FnOnce(*mut Ostream)) {
    let mut guard = CxxObj::<STRINGSTREAM_WORDS>::new();
    let ss = guard.ptr();
    // SAFETY: `ss` is stringstream-sized storage, constructed before the
    // guard owns it; the string is read out before the buffer is released.
    unsafe {
        stringstream_ctor(ss);
        guard.constructed(destroy_stringstream);
        insert(ss.add(L::StdStringstream_ostream).cast());
        stringstream_str(ret, ss);
        release_stringstream_buf(ss);
    }
}

macro_rules! marker {
    // Used only as type arguments, never constructed.
    ($($name:ident),*) => { $(#[allow(dead_code)] pub(crate) struct $name;)* };
}
marker!(EInt, EBool, EFloat, EDouble, EString, EBinary, ETimestamp, EDecimal, EObjectId, EUuid, EObjKey, EObjLink,
    EMixed, ETypeOfValue, ENull, EGeospatial);

impl Elem for EInt {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_int(ret, rd(v, 8));
        }
    }
}
impl Elem for EBool {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_bool(ret, rd::<u8>(v, 8) as i32);
        }
    }
}
impl Elem for EFloat {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_float(ret, rd(v, 8));
        }
    }
}
impl Elem for EDouble {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_double(ret, rd(v, 8));
        }
    }
}
impl Elem for EString {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_string(ret, rd(v, 8), rd(v, 16));
        }
    }
}
impl Elem for EBinary {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_binary(ret, rd(v, 8), rd(v, 16));
        }
    }
}
impl Elem for ETimestamp {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_timestamp(ret, rd(v, 8), rd(v, 16));
        }
    }
}
impl Elem for EObjectId {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_object_id(ret, rd(v, 8), rd(v, 16));
        }
    }
}
impl Elem for EUuid {
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_uuid(ret, rd(v, 8), rd(v, 16));
        }
    }
}
impl Elem for ENull {
    unsafe fn print(ret: *mut u8, _v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_null(ret);
        }
    }
}
impl Elem for ETypeOfValue {
    /// `print_value(val.get_type_of_value())`: `TypeOfValue(int_val)` (which
    /// throws on 0) is built before the call.
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            let mut t = TypeOfValue { m_attributes: 0 };
            ctor_attributes_c1(&mut t, rd(v, 8));
            print_value_type_of_value(ret, t.m_attributes);
        }
    }
}
impl Elem for EObjLink {
    unsafe fn print(ret: *mut u8, v: *const u8, state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            print_value_obj_link(ret, rd(v, 8), rd::<u32>(v, 16) as u64, rd(state, L::SerialisationState_group));
        }
    }
}
impl Elem for EObjKey {
    /// With a target table the key is printed as a link into it.
    /// `get<ObjKey>()` reads the key at 8 for both `Link` and `TypedLink`.
    unsafe fn print(ret: *mut u8, v: *const u8, state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            let key: i64 = rd(v, 8);
            let tt = state.add(L::SerialisationState_target_table) as *const TableRefRepr;
            if const_table_ref_bool(tt) {
                let table = const_table_ref_arrow(tt);
                let tk: u32 = crate::table::Table::from_ptr(table).key();
                print_value_obj_link(ret, key, tk as u64, rd(state, L::SerialisationState_group));
            } else {
                print_value_obj_key(ret, key);
            }
        }
    }
}
impl Elem for EMixed {
    unsafe fn print(ret: *mut u8, v: *const u8, state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            if rd::<u32>(v, 0) == MT_TYPED_LINK {
                print_value_obj_link(ret, rd(v, 8), rd::<u32>(v, 16) as u64, rd(state, L::SerialisationState_group));
            } else {
                print_via_stringstream(ret, |os| {
                    ostream_insert_mixed(os, v);
                });
            }
        }
    }
}
impl Elem for EDecimal {
    /// `ss << d` is `ss << d.to_string()`: the temporary string is built
    /// after the stringstream.
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            let dec: [u64; 2] = rd(v, 8);
            print_via_stringstream(ret, |os| {
                let mut s = LocalString::new();
                crate::decimal128::to_string(s.ptr(), &crate::abi::decimal::Decimal128 { w: dec });
                let g = crate::query_engine::StringGuard(s.ptr());
                ostream_insert(os, crate::serializer::s_ptr(s.ptr()), crate::serializer::s_len(s.ptr()) as isize);
                drop(g);
            });
        }
    }
}
impl Elem for EGeospatial {
    /// `print_value(val.get<Geospatial>())`: the generic `print_value<T>`
    /// with `T = Geospatial`, so the argument is a copy (built before the
    /// stringstream) and printed with `operator<<`.
    unsafe fn print(ret: *mut u8, v: *const u8, _state: *mut u8) {
        // SAFETY: the trait contract: `v` holds this type, `ret` and `state` are live.
        unsafe {
            let src: *const u8 = rd(v, 8);
            let mut copy = CxxObj::<{ L::Geospatial_SIZE / 8 }>::new();
            let g = copy.ptr();
            super::geo::geospatial_copy(g, src);
            copy.constructed(crate::geospatial::geospatial_destroy);
            print_via_stringstream(ret, |os| {
                ostream_insert_geospatial(crate::to_string::OStream::from_raw(os), &*g.cast());
            });
        }
    }
}

/// `value_to_string(ndx, state)`: "NULL" for null, else the element print.
///
/// # Safety
///
/// As [`Elem::print`], except that `v` may be null.
pub(crate) unsafe fn value_to_string<T: Elem>(ret: *mut u8, v: *const u8, state: *mut u8) {
    // SAFETY: the caller's contract; the type tag is at 0.
    unsafe {
        if rd::<u32>(v, 0) == MT_NULL {
            std_string_from_bytes(ret, b"NULL");
        } else {
            T::print(ret, v, state);
        }
    }
}
