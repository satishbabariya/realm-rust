//! `void Cluster::dump_objects(int64_t key_offset, std::string lead) const`
//! (debug output to `std::cout`, compiled into release builds).
//!
//! The inline stream operators are mirrored on the same out-of-line libstdc++
//! entry points the oracle calls: `__ostream_insert` for literals and
//! `std::string`s, `operator<<(ostream&, const char*)` for runtime C strings,
//! `operator<<(ostream&, char)` for each `StringData` character,
//! `_M_insert<long / unsigned long / double / const void*>` for numbers, and
//! `put(widen('\n'))` + `flush()` for `std::endl`. `std::hex` / `std::dec`
//! rewrite the basefield bits of `ios_base::_M_flags`.

use super::*;
use crate::array_blob::BinaryData;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::global_key::{ios_of, set_flags_field};

extern "C" {
    #[link_name = "_ZSt4cout"]
    static mut STD_COUT: u8;
}
extern "C-unwind" {
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(out: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_PKc"]
    fn insert_cstr(out: *mut u8, s: *const u8) -> *mut u8;
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_c"]
    fn insert_char(out: *mut u8, c: i32) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertIlEERSoT_"]
    fn insert_long(out: *mut u8, v: i64) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertImEERSoT_"]
    fn insert_ulong(out: *mut u8, v: u64) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertIdEERSoT_"]
    fn insert_double(out: *mut u8, v: f64) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertIPKvEERSoT_"]
    fn insert_ptr(out: *mut u8, v: *const u8) -> *mut u8;
    #[link_name = "_ZNSo3putEc"]
    fn ostream_put(out: *mut u8, c: i32) -> *mut u8;
    #[link_name = "_ZNSo5flushEv"]
    fn ostream_flush(out: *mut u8) -> *mut u8;
    #[link_name = "_ZNKSt5ctypeIcE13_M_widen_initEv"]
    fn ctype_widen_init(ct: *const u8);
    #[link_name = "_ZSt16__throw_bad_castv"]
    fn throw_bad_cast() -> !;

    #[link_name = "_ZN5realmlsERSoRKNS_5MixedE"]
    fn insert_mixed(out: *mut u8, m: *const Mixed) -> *mut u8;
    #[link_name = "_ZNK5realm4util9Printable5printERSob"]
    fn printable_print(this: *const Printable, out: *mut u8, quote: bool);
    #[link_name = "_ZNK5realm9Timestamp9to_stringERSt5arrayIcLm32EE"]
    fn timestamp_to_string(this: *const Timestamp, buf: *mut [u8; 32]) -> *const u8;
    #[link_name = "_ZNK5realm8ObjectId9to_stringB5cxx11Ev"]
    fn object_id_to_string(ret: *mut u8, this: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm10Decimal1289to_stringB5cxx11Ev"]
    fn decimal_to_string(ret: *mut u8, this: *const [u64; 2]) -> *mut u8;
    #[link_name = "_ZNK5realm10Decimal1287is_nullEv"]
    fn decimal_is_null(this: *const [u64; 2]) -> bool;
    #[link_name = "_ZNK5realm15ArrayDecimal1283getEm"]
    fn array_decimal_get(this: *const u8, ndx: usize) -> Dec;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Dec {
    lo: u64,
    hi: u64,
}
const _: () = assert!(core::mem::size_of::<Dec>() == L::Decimal128_SIZE);

/// `std::ios_base::dec`
const IOS_DEC: u32 = 2;

unsafe fn cout() -> *mut u8 {
    &raw mut STD_COUT
}
unsafe fn lit(os: *mut u8, s: &[u8]) {
    ostream_insert(os, s.as_ptr(), s.len() as isize);
}
unsafe fn std_string(os: *mut u8, s: &mut LocalString) {
    let b = s.bytes();
    ostream_insert(os, b.as_ptr(), b.len() as isize);
}

/// `os.widen(c)` (inline `ctype<char>::widen`).
unsafe fn widen(os: *mut u8, c: u8) -> i32 {
    let ios = ios_of(os);
    let ct = *(ios.add(L::BasicIos_M_ctype) as *const *const u8);
    if ct.is_null() {
        throw_bad_cast();
    }
    if *ct.add(L::CtypeChar_M_widen_ok) != 0 {
        return *(ct.add(L::CtypeChar_M_widen_ok + 1 + c as usize) as *const i8) as i32;
    }
    ctype_widen_init(ct);
    let vt = *(ct as *const *const u8);
    let f = *(vt.add(L::CtypeChar_do_widen_VOFF) as *const unsafe extern "C-unwind" fn(*const u8, i32) -> i8);
    if f as *const () != crate::global_key::do_widen_addr() {
        f(ct, c as i32) as i32
    } else {
        c as i8 as i32
    }
}
/// `os << std::endl`
unsafe fn endl(os: *mut u8) {
    let c = widen(os, b'\n');
    ostream_put(os, c);
    ostream_flush(os);
}

/// `os << StringData`
unsafe fn insert_string_data(os: *mut u8, d: StringData) {
    if d.data.is_null() {
        lit(os, b"<null>");
    } else {
        for i in 0..d.size {
            insert_char(os, *d.data.add(i) as i8 as i32);
        }
    }
}
/// `os << BinaryData`
unsafe fn insert_binary_data(os: *mut u8, d: BinaryData) {
    if d.data.is_null() {
        lit(os, b"null");
    } else {
        lit(os, b"BinaryData(");
        insert_ptr(os, d.data);
        lit(os, b", ");
        insert_ulong(os, d.size as u64);
        lit(os, b")");
    }
}

/// `os << ColumnType` → `util::Printable(col_type).print(os, false)`
unsafe fn insert_column_type(os: *mut u8, t: u64) {
    let name: &'static [u8] = match t {
        0 => b"col_type_Int",
        1 => b"col_type_Bool",
        2 => b"col_type_String",
        4 => b"col_type_Binary",
        6 => b"col_type_Mixed",
        8 => b"col_type_Timestamp",
        9 => b"col_type_Float",
        10 => b"col_type_Double",
        11 => b"col_type_Decimal",
        12 => b"col_type_Link",
        14 => b"col_type_BackLink",
        15 => b"col_type_ObjectId",
        16 => b"col_type_TypedLink",
        17 => b"col_type_UUID",
        5 => b"col_type_OldTable",
        7 => b"col_type_OldDateTime",
        3 => b"col_type_OldStringEnum",
        _ => b"",
    };
    let p = if name.is_empty() { p_int(t as i64) } else { p_bytes(name) };
    printable_print(&p, os, false);
}

#[export_name = "_ZNK5realm7Cluster12dump_objectsElNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn cluster_dump_objects(this: *const u8, key_offset: i64, lead: *const u8) {
    let os = cout();
    let lead_bytes = || crate::serializer::s_bytes(lead);
    let put_lead = || {
        let b = lead_bytes();
        ostream_insert(os, b.as_ptr(), b.len() as isize);
    };
    put_lead();
    lit(os, b"leaf - size: ");
    insert_ulong(os, cluster_node_size(this) as u64);
    endl(os);
    if !keys_attached(this) {
        put_lead();
        lit(os, b"compact form");
        endl(os);
    }
    let alloc = alloc_of(this);
    let mut i: u32 = 0;
    while (i as usize) < cluster_node_size(this) {
        let iu = i as usize;
        let key_value = if keys_attached(this) { au::get(keys(this), iu) as i64 } else { i as i64 };
        put_lead();
        lit(os, b"key: ");
        set_flags_field(os, L::IosFmt_basefield, L::IosFmt_hex);
        insert_long(os, key_value.wrapping_add(key_offset));
        set_flags_field(os, L::IosFmt_basefield, IOS_DEC);
        for_each_column(owning_table(this), |col| dump_column(this, alloc, os, col, iu));
        endl(os);
        i += 1;
    }
}

unsafe fn dump_column(this: *const u8, alloc: *const u8, os: *mut u8, col: i64, i: usize) {
    let j = col_idx(col) + 1;
    let r = arr(this).get(j) as usize;
    if col_attrs(col) & ATTR_LIST != 0 {
        let mut rb = LeafBuf::new();
        let refs = rb.construct(Kind::Ref, alloc);
        refs.init_from_ref(r);
        lit(os, b", {");
        let r = refs.base().get(i) as usize;
        if r != 0 {
            if col_type(col) == CT_INT {
                let mut ib = crate::abi::array::stack_array(alloc);
                let ints = ib.ptr();
                ints.init_from_ref(r);
                for n in 0..ints.size() {
                    insert_long(os, ints.get(n));
                    lit(os, b", ");
                }
            } else {
                insert_column_type(os, col_type(col));
            }
        }
        lit(os, b"}");
        return;
    }
    let mut b = LeafBuf::new();
    match col_type(col) {
        CT_INT => {
            if col_attrs(col) & ATTR_NULLABLE != 0 {
                let a = b.construct(Kind::IntNull, alloc);
                a.init_from_ref(r);
                let base = a.base();
                let v = base.get(i + 1);
                if v == base.get(0) {
                    lit(os, b", null");
                } else {
                    lit(os, b", ");
                    insert_long(os, v);
                }
            } else {
                let mut ab = crate::abi::array::stack_array(alloc);
                let a = ab.ptr();
                a.init_from_ref(r);
                lit(os, b", ");
                insert_long(os, a.get(i));
            }
        }
        CT_BOOL => {
            let a = b.construct(Kind::BoolNull, alloc);
            a.init_from_ref(r);
            let v = a.base().get(i);
            let s: &core::ffi::CStr = if v == 3 {
                c"null"
            } else if v != 0 {
                c"true"
            } else {
                c"false"
            };
            lit(os, b", ");
            insert_cstr(os, s.as_ptr().cast());
        }
        CT_FLOAT => {
            let a = b.construct(Kind::Float, alloc);
            a.init_from_ref(r);
            let bits = *(a.base().data() as *const u32).add(i);
            if bits == 0x7fc0_00aa {
                lit(os, b", null");
            } else {
                lit(os, b", ");
                insert_double(os, f32::from_bits(bits) as f64);
            }
        }
        CT_DOUBLE => {
            let a = b.construct(Kind::Double, alloc);
            a.init_from_ref(r);
            let bits = *(a.base().data() as *const u64).add(i);
            if bits == 0x7ff8_0000_0000_00aa {
                lit(os, b", null");
            } else {
                lit(os, b", ");
                insert_double(os, f64::from_bits(bits));
            }
        }
        CT_STRING => {
            let a = b.construct(Kind::String, alloc);
            a.set_spec(tree_top(this), col_idx(col) as u32);
            a.init_from_ref(r);
            lit(os, b", ");
            insert_string_data(os, crate::array_string::get(a.p, i));
        }
        CT_BINARY => {
            let a = b.construct(Kind::Binary, alloc);
            a.init_from_ref(r);
            lit(os, b", ");
            insert_binary_data(os, crate::array_binary::get(a.p, i));
        }
        CT_MIXED => {
            let a = b.construct(Kind::Mixed, alloc);
            a.init_from_ref(r);
            lit(os, b", ");
            let mut m = Mixed { m_type: 0, _pad: 0, w: [0; 2] };
            crate::array_mixed::get(&mut m, a.p, i);
            insert_mixed(os, &m);
        }
        CT_TIMESTAMP => {
            let a = b.construct(Kind::Timestamp, alloc);
            a.init_from_ref(r);
            // ArrayTimestamp::is_null / get (inline): m_seconds is an
            // ArrayIntNull, m_nanoseconds an Array.
            let secs = ArrayPtr(a.p.add(L::ArrayTimestamp_m_seconds));
            let nanos = ArrayPtr(a.p.add(L::ArrayTimestamp_m_nanoseconds));
            let s = secs.get(i + 1);
            if s == secs.get(0) {
                lit(os, b", null");
            } else {
                lit(os, b", ");
                let ts = Timestamp { seconds: s, nanoseconds: nanos.get(i) as i32, is_null: false };
                let mut buf = [0u8; 32];
                insert_cstr(os, timestamp_to_string(&ts, &mut buf));
            }
        }
        CT_DECIMAL => {
            let a = b.construct(Kind::Decimal, alloc);
            a.init_from_ref(r);
            let base = a.base();
            let null = if crate::node::get_width_from_header(base.header()) == 0 {
                *base.header().add(4) & 0x20 == 0
            } else {
                let d = array_decimal_get(a.p, i);
                decimal_is_null(&[d.lo, d.hi])
            };
            if null {
                lit(os, b", null");
            } else {
                lit(os, b", ");
                let d = array_decimal_get(a.p, i);
                let mut s = LocalString::with(|p| {
                    decimal_to_string(p, &[d.lo, d.hi]);
                });
                std_string(os, &mut s);
            }
        }
        CT_OBJECTID => {
            let a = b.construct(Kind::ObjectIdNull, alloc);
            a.init_from_ref(r);
            let v = crate::array_fixed_bytes::object_id::null_get(a.p, i);
            if v.hi & (1u64 << 32) == 0 {
                lit(os, b", null");
            } else {
                lit(os, b", ");
                let mut id = [0u8; 16];
                id[..8].copy_from_slice(&v.lo.to_ne_bytes());
                id[8..].copy_from_slice(&v.hi.to_ne_bytes());
                let mut s = LocalString::with(|p| {
                    object_id_to_string(p, id.as_ptr());
                });
                std_string(os, &mut s);
            }
        }
        CT_UUID => {
            let a = b.construct(Kind::UuidNull, alloc);
            a.init_from_ref(r);
            let mut v = [0u8; 17];
            crate::array_fixed_bytes::uuid::null_get(v.as_mut_ptr(), a.p, i);
            if v[16] == 0 {
                lit(os, b", null");
            } else {
                lit(os, b", ");
                let mut m = Mixed { m_type: L::Mixed_TYPE_UUID as u32, _pad: 0, w: [0; 2] };
                core::ptr::copy_nonoverlapping(v.as_ptr(), m.w.as_mut_ptr().cast::<u8>(), 16);
                insert_mixed(os, &m);
            }
        }
        CT_LINK => {
            let a = b.construct(Kind::Key, alloc);
            a.init_from_ref(r);
            lit(os, b", ");
            lit(os, b"ObjKey(");
            insert_long(os, a.base().get(i).wrapping_sub(1));
            lit(os, b")");
        }
        CT_BACKLINK => {}
        _ => lit(os, b", Error"),
    }
}
