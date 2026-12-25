//! `query_parser::Arguments`, the anonymous `MixedArguments`, and
//! `ParserDriver::get_arg_for_*`.

use super::*;
use crate::abi::decimal::Decimal128;
use crate::obj::{mixed_int, mixed_key, mixed_link, mixed_null, mixed_string, mixed_timestamp, ObjLink};
use crate::query::q_build::{ObjectIdArg, UuidArg};
use crate::string_data::StringData;

// `Arguments` virtual slots (from the vptr).
pub(crate) const A_BOOL: usize = 0x10;
pub(crate) const A_LONG: usize = 0x18;
pub(crate) const A_FLOAT: usize = 0x20;
pub(crate) const A_DOUBLE: usize = 0x28;
pub(crate) const A_STRING: usize = 0x30;
pub(crate) const A_BINARY: usize = 0x38;
pub(crate) const A_TIMESTAMP: usize = 0x40;
pub(crate) const A_OBJECT_INDEX: usize = 0x48;
pub(crate) const A_OBJECTID: usize = 0x50;
pub(crate) const A_DECIMAL: usize = 0x58;
pub(crate) const A_UUID: usize = 0x60;
pub(crate) const A_OBJLINK: usize = 0x68;
pub(crate) const A_GEOSPATIAL: usize = 0x70;
pub(crate) const A_LIST: usize = 0x78;
pub(crate) const A_IS_NULL: usize = 0x80;
pub(crate) const A_IS_LIST: usize = 0x88;
pub(crate) const A_TYPE: usize = 0x90;
pub(crate) const A_MIXED: usize = 0x98;
/// `Arguments::m_count`
const A_COUNT: usize = 8;

pub(crate) const TYPE_INT: i32 = 0;
pub(crate) const TYPE_BOOL: i32 = 1;
pub(crate) const TYPE_STRING: i32 = 2;
pub(crate) const TYPE_BINARY: i32 = 4;
pub(crate) const TYPE_TIMESTAMP: i32 = 8;
pub(crate) const TYPE_FLOAT: i32 = 9;
pub(crate) const TYPE_DOUBLE: i32 = 10;
pub(crate) const TYPE_DECIMAL: i32 = 11;
pub(crate) const TYPE_LINK: i32 = 12;
pub(crate) const TYPE_OBJECTID: i32 = 15;
pub(crate) const TYPE_TYPEDLINK: i32 = 16;
pub(crate) const TYPE_UUID: i32 = 17;

// Typed virtual calls on an `Arguments&`.
pub(crate) unsafe fn a_bool(a: *mut u8, n: usize) -> bool {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> bool>(a, A_BOOL)(a, n)
}
pub(crate) unsafe fn a_long(a: *mut u8, n: usize) -> i64 {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> i64>(a, A_LONG)(a, n)
}
pub(crate) unsafe fn a_float(a: *mut u8, n: usize) -> f32 {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> f32>(a, A_FLOAT)(a, n)
}
pub(crate) unsafe fn a_double(a: *mut u8, n: usize) -> f64 {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> f64>(a, A_DOUBLE)(a, n)
}
pub(crate) unsafe fn a_string(a: *mut u8, n: usize) -> StringData {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> StringData>(a, A_STRING)(a, n)
}
pub(crate) unsafe fn a_binary(a: *mut u8, n: usize) -> StringData {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> StringData>(a, A_BINARY)(a, n)
}
pub(crate) unsafe fn a_timestamp(a: *mut u8, n: usize) -> crate::array_timestamp::Timestamp {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> crate::array_timestamp::Timestamp>(a, A_TIMESTAMP)(a, n)
}
pub(crate) unsafe fn a_object_index(a: *mut u8, n: usize) -> i64 {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> i64>(a, A_OBJECT_INDEX)(a, n)
}
pub(crate) unsafe fn a_objectid(a: *mut u8, n: usize) -> ObjectIdArg {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> ObjectIdArg>(a, A_OBJECTID)(a, n)
}
pub(crate) unsafe fn a_decimal(a: *mut u8, n: usize) -> Decimal128 {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> Decimal128>(a, A_DECIMAL)(a, n)
}
pub(crate) unsafe fn a_uuid(a: *mut u8, n: usize) -> UuidArg {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> UuidArg>(a, A_UUID)(a, n)
}
pub(crate) unsafe fn a_objlink(a: *mut u8, n: usize) -> ObjLink {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> ObjLink>(a, A_OBJLINK)(a, n)
}
/// `Geospatial geospatial_for_argument(n)` into `ret` (uninitialized).
pub(crate) unsafe fn a_geospatial(ret: *mut u8, a: *mut u8, n: usize) {
    vf::<unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> *mut u8>(a, A_GEOSPATIAL)(ret, a, n);
}
/// `std::vector<Mixed> list_for_argument(n)` into `ret` (uninitialized).
pub(crate) unsafe fn a_list(ret: *mut CxxVec<24>, a: *mut u8, n: usize) {
    vf::<unsafe extern "C-unwind" fn(*mut CxxVec<24>, *mut u8, usize) -> *mut CxxVec<24>>(a, A_LIST)(ret, a, n);
}
pub(crate) unsafe fn a_is_null(a: *mut u8, n: usize) -> bool {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> bool>(a, A_IS_NULL)(a, n)
}
pub(crate) unsafe fn a_is_list(a: *mut u8, n: usize) -> bool {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> bool>(a, A_IS_LIST)(a, n)
}
pub(crate) unsafe fn a_type(a: *mut u8, n: usize) -> i32 {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> i32>(a, A_TYPE)(a, n)
}
pub(crate) unsafe fn a_mixed(a: *mut u8, n: usize) -> Mixed {
    vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> Mixed>(a, A_MIXED)(a, n)
}

/// `void Arguments::verify_ndx(size_t ndx) const`: the message is built
/// before the exception is allocated.
#[export_name = "_ZNK5realm12query_parser9Arguments10verify_ndxEm"]
pub unsafe extern "C-unwind" fn arguments_verify_ndx(this: *const u8, ndx: usize) {
    let count: usize = rd(this, A_COUNT);
    if ndx < count {
        return;
    }
    let mut msg = LocalString::new();
    if count != 0 {
        let s: &[u8] = if count == 1 { b" is" } else { b"s are" };
        format_into(
            msg.ptr(),
            c"Request for argument at index %1 but only %2 argument%3 provided",
            &[p_u(ndx as u64), p_u(count as u64), p_sv(s)],
        );
    } else {
        format_into(msg.ptr(), c"Request for argument at index %1 but no arguments are provided", &[p_u(ndx as u64)]);
    }
    let g = StringGuard(msg.ptr());
    let pe = PendingException::new(L::Exception_SIZE);
    super::throw_with_guard(pe, QErr::Arg, s_bytes(msg.ptr()), g)
}

/// `try { f(); } catch (const std::exception&) {}`: `true` if caught.
fn catch_std_exception<F: FnOnce()>(f: F) -> bool {
    unsafe { crate::object_store::shared_realm::catch_std_exception(f, |_| {}) }
}

fn mixed_bool(b: bool) -> Mixed {
    Mixed { m_type: (TYPE_BOOL + 1) as u32, _pad: 0, w: [b as u64, 0] }
}
fn mixed_binary(s: StringData) -> Mixed {
    if s.data.is_null() {
        mixed_null()
    } else {
        Mixed { m_type: (TYPE_BINARY + 1) as u32, _pad: 0, w: [s.data as u64, s.size as u64] }
    }
}
pub(crate) fn mixed_objectid(o: ObjectIdArg) -> Mixed {
    let mut m = Mixed { m_type: (TYPE_OBJECTID + 1) as u32, _pad: 0, w: [0; 2] };
    unsafe { core::ptr::write_unaligned(m.w.as_mut_ptr().cast::<ObjectIdArg>(), o) };
    m
}
pub(crate) fn mixed_uuid(u: UuidArg) -> Mixed {
    let mut m = Mixed { m_type: (TYPE_UUID + 1) as u32, _pad: 0, w: [0; 2] };
    unsafe { core::ptr::write_unaligned(m.w.as_mut_ptr().cast::<UuidArg>(), u) };
    m
}
pub(crate) unsafe fn mixed_dec(d: Decimal128) -> Mixed {
    crate::table::aggregates::mixed_decimal(&d)
}
fn st(s: crate::string_data::StringData) -> crate::array_string_short::StringData {
    crate::array_string_short::StringData { data: s.data, size: s.size }
}

/// `Mixed Arguments::mixed_for_argument(size_t arg_no)`
#[export_name = "_ZN5realm12query_parser9Arguments18mixed_for_argumentEm"]
pub unsafe extern "C-unwind" fn arguments_mixed_for_argument(this: *mut u8, n: usize) -> Mixed {
    match a_type(this, n) {
        TYPE_INT => mixed_int(a_long(this, n)),
        TYPE_STRING => mixed_string(st(a_string(this, n))),
        TYPE_BINARY => mixed_binary(a_binary(this, n)),
        TYPE_BOOL => mixed_bool(a_bool(this, n)),
        TYPE_FLOAT => crate::table::aggregates::mixed_float(a_float(this, n)),
        TYPE_DOUBLE => crate::table::aggregates::mixed_double(a_double(this, n)),
        TYPE_TIMESTAMP => {
            let mut r = mixed_null();
            let rp = &raw mut r;
            if !catch_std_exception(|| *rp = mixed_timestamp(a_timestamp(this, n))) {
                return r;
            }
            mixed_objectid(a_objectid(this, n))
        }
        TYPE_OBJECTID => {
            let mut r = mixed_null();
            let rp = &raw mut r;
            if !catch_std_exception(|| *rp = mixed_objectid(a_objectid(this, n))) {
                return r;
            }
            mixed_timestamp(a_timestamp(this, n))
        }
        TYPE_DECIMAL => mixed_dec(a_decimal(this, n)),
        TYPE_UUID => mixed_uuid(a_uuid(this, n)),
        TYPE_LINK => mixed_key(a_object_index(this, n)),
        TYPE_TYPEDLINK => mixed_link(a_objlink(this, n)),
        _ => mixed_null(),
    }
}

// --- ParserDriver::get_arg_for_* ---------------------------------------------

/// `PathElement ParserDriver::get_arg_for_index(const std::string& i)`
#[export_name = "_ZN5realm12query_parser12ParserDriver17get_arg_for_indexERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_arg_for_index(ret: *mut u8, drv: *mut u8, i: *const u8) -> *mut u8 {
    let n = arg_number(i, 1);
    let a = drv_args(drv);
    if a_is_null(a, n) || a_is_list(a, n) {
        throw_lit(QErr::Query, b"Invalid index parameter");
    }
    match a_type(a, n) {
        TYPE_INT => {
            wr(ret, 0, a_long(a, n) as usize);
            wr::<i32>(ret, L::PathElement_m_type, L::PathElement_Type_index);
        }
        TYPE_STRING => {
            let s = a_string(a, n);
            let b: &[u8] = if s.size == 0 { b"" } else { core::slice::from_raw_parts(s.data, s.size) };
            std_string_from_bytes(ret, b);
            wr::<i32>(ret, L::PathElement_m_type, L::PathElement_Type_key);
        }
        _ => throw_lit(QErr::Query, b"Invalid index type"),
    }
    ret
}

/// `std::string ParserDriver::get_arg_for_key_path(const std::string& i)`
#[export_name = "_ZN5realm12query_parser12ParserDriver20get_arg_for_key_pathERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_arg_for_key_path(ret: *mut u8, drv: *mut u8, i: *const u8) -> *mut u8 {
    let n = arg_number(i, 2);
    let a = drv_args(drv);
    if a_is_null(a, n) || a_is_list(a, n) {
        throw_fmt(QErr::Arg, c"Null or list cannot be used for parameter '%1'", || [p_str(i)]);
    }
    let t = a_type(a, n);
    if t != TYPE_STRING {
        throw_fmt(QErr::Arg, c"Invalid index type for '%1'. Expected a string, but found type '%2'", || {
            [p_str(i), p_cstr(type_name(t))]
        });
    }
    let s = a_string(a, n);
    let b: &[u8] = if s.size == 0 { b"" } else { core::slice::from_raw_parts(s.data, s.size) };
    std_string_from_bytes(ret, b);
    ret
}

/// `double ParserDriver::get_arg_for_coordinate(const std::string& str)`
#[export_name = "_ZN5realm12query_parser12ParserDriver22get_arg_for_coordinateERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_arg_for_coordinate(drv: *mut u8, s: *const u8) -> f64 {
    let n = arg_number(s, 1);
    let a = drv_args(drv);
    if a_is_null(a, n) {
        throw_fmt(QErr::Query, c"NULL cannot be used in coordinate at argument '%1'", || [p_str(s)]);
    }
    if a_is_list(a, n) {
        throw_fmt(QErr::Query, c"A list cannot be used in a coordinate at argument '%1'", || [p_str(s)]);
    }
    let t = a_type(a, n);
    match t {
        TYPE_INT => a_long(a, n) as f64,
        TYPE_DOUBLE => a_double(a, n),
        TYPE_FLOAT => a_float(a, n) as f64,
        _ => throw_fmt(QErr::Query, c"Invalid parameter '%1' used in coordinate at argument '%2'", || {
            [p_cstr(type_name(t)), p_str(s)]
        }),
    }
}

// --- MixedArguments ----------------------------------------------------------

/// `mpark::variant<Mixed, std::vector<Mixed>>`: 24 bytes of storage, the
/// index at 0x18 (`-1` when valueless).
const ARG_SIZE: usize = 0x20;
const ARG_INDEX: usize = 0x18;
/// `MixedArguments::m_args`
const MA_ARGS: usize = 0x10;
const MA_SIZE: usize = 0x28;

core::arch::global_asm!(
    r#"
    .section .rodata.realm_rs_mixed_arguments_ts,"a"
    .p2align 4
realm_rs_mixed_arguments_ts:
    .asciz "*N12_GLOBAL__N_114MixedArgumentsE"
    .section .data.rel.ro.realm_rs_mixed_arguments_ti,"aw"
    .p2align 3
realm_rs_mixed_arguments_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_rs_mixed_arguments_ts
    .quad _ZTIN5realm12query_parser9ArgumentsE
    .section .data.rel.ro.realm_rs_mixed_arguments_vt,"aw"
    .p2align 3
    .globl realm_rs_mixed_arguments_vt
    .hidden realm_rs_mixed_arguments_vt
realm_rs_mixed_arguments_vt:
    .quad 0
    .quad realm_rs_mixed_arguments_ti
    .quad realm_rs_ma_d1
    .quad realm_rs_ma_d0
    .quad realm_rs_ma_bool
    .quad realm_rs_ma_long
    .quad realm_rs_ma_float
    .quad realm_rs_ma_double
    .quad realm_rs_ma_string
    .quad realm_rs_ma_binary
    .quad realm_rs_ma_timestamp
    .quad realm_rs_ma_object_index
    .quad realm_rs_ma_objectid
    .quad realm_rs_ma_decimal
    .quad realm_rs_ma_uuid
    .quad realm_rs_ma_objlink
    .quad realm_rs_ma_geospatial
    .quad realm_rs_ma_list
    .quad realm_rs_ma_is_null
    .quad realm_rs_ma_is_list
    .quad realm_rs_ma_type
    .quad realm_rs_ma_mixed
    .text
"#,
    options(att_syntax)
);
extern "C" {
    static realm_rs_mixed_arguments_vt: [*const u8; 22];
}

unsafe fn ma_arg(this: *const u8, n: usize) -> *const u8 {
    rd::<*const u8>(this, MA_ARGS).add(n * ARG_SIZE)
}

/// Copies a `std::vector<Mixed>` (trivially copyable elements).
unsafe fn mixed_vec_copy(dst: *mut CxxVec<24>, src: *const CxxVec<24>) {
    let n = (*src).end as usize - (*src).begin as usize;
    *dst = CxxVec::new();
    let p = if n == 0 {
        core::ptr::null_mut()
    } else {
        if n > 0x7ffffffffffffff8 {
            throw_bad_array_new_length();
        }
        crate::cxx::operator_new(n)
    };
    (*dst).begin = p;
    (*dst).end = p;
    (*dst).cap = p.add(n);
    if n != 0 {
        core::ptr::copy_nonoverlapping((*src).begin, p, n);
    }
    (*dst).end = p.add(n);
}

/// `std::vector<Arg>` copy: each variant copy-constructed in turn; the
/// built ones are destroyed if a copy throws.
unsafe fn args_copy(dst: *mut CxxVec<ARG_SIZE>, src: *const CxxVec<ARG_SIZE>) {
    let n = (*src).end as usize - (*src).begin as usize;
    *dst = CxxVec::new();
    if n == 0 {
        return;
    }
    if n > 0x7fffffffffffffe0 {
        throw_bad_array_new_length();
    }
    let p = crate::cxx::operator_new(n);
    (*dst).begin = p;
    (*dst).end = p;
    (*dst).cap = p.add(n);
    struct G(*mut CxxVec<ARG_SIZE>, *mut u8);
    impl Drop for G {
        fn drop(&mut self) {
            unsafe {
                let mut q = (*self.0).begin;
                while q != self.1 {
                    arg_destroy(q);
                    q = q.add(ARG_SIZE);
                }
                (*self.0).free_storage();
            }
        }
    }
    let mut g = G(dst, p);
    let mut s = (*src).begin as *const u8;
    let mut d = p;
    while s != (*src).end as *const u8 {
        wr::<u8>(d, 0, 0);
        wr::<u32>(d, ARG_INDEX, u32::MAX);
        match rd::<u32>(s, ARG_INDEX) {
            u32::MAX => {}
            0 => {
                core::ptr::copy_nonoverlapping(s, d, 24);
                wr::<u32>(d, ARG_INDEX, 0);
            }
            _ => {
                mixed_vec_copy(d.cast(), s.cast());
                wr::<u32>(d, ARG_INDEX, 1);
            }
        }
        s = s.add(ARG_SIZE);
        d = d.add(ARG_SIZE);
        g.1 = d;
    }
    core::mem::forget(g);
    (*dst).end = d;
}

unsafe fn arg_destroy(a: *mut u8) {
    let i = rd::<u32>(a, ARG_INDEX);
    if i.wrapping_sub(1) <= 0xfffffffd {
        (*(a as *mut CxxVec<24>)).free_storage();
    }
}

/// `MixedArguments` on the stack.
pub(crate) struct MixedArgumentsObj {
    buf: [u64; MA_SIZE / 8],
    armed: bool,
}
impl MixedArgumentsObj {
    pub(crate) fn new() -> Self {
        MixedArgumentsObj { buf: [0; MA_SIZE / 8], armed: false }
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    /// `MixedArguments(const std::vector<Arg>& args)`, in place.
    pub(crate) unsafe fn construct(&mut self, args: *const CxxVec<ARG_SIZE>) {
        let p = self.p();
        wr(p, 0, realm_rs_mixed_arguments_vt.as_ptr().add(2));
        wr(p, A_COUNT, (*args).len());
        args_copy(p.add(MA_ARGS).cast(), args);
        self.armed = true;
    }
    /// `MixedArguments(const std::vector<Mixed>& args)`, in place: `m_args`
    /// reserved, then each Mixed pushed as an `Arg`.
    pub(crate) unsafe fn construct_from_mixed(&mut self, args: *const CxxVec<24>) {
        let p = self.p();
        let n = (*args).len();
        let mut v = CxxVec::<ARG_SIZE>::new();
        if n != 0 {
            if n > isize::MAX as usize / ARG_SIZE {
                crate::query_engine::throw_length_error(c"vector::reserve".as_ptr().cast());
            }
            let b = crate::cxx::operator_new(n * ARG_SIZE);
            v.begin = b;
            v.cap = b.add(n * ARG_SIZE);
            for i in 0..n {
                let d = b.add(i * ARG_SIZE);
                core::ptr::copy_nonoverlapping((*args).begin.add(i * 24), d, 24);
                wr::<u32>(d, ARG_INDEX, 0);
            }
            v.end = v.cap;
        }
        wr(p, 0, realm_rs_mixed_arguments_vt.as_ptr().add(2));
        wr(p, A_COUNT, n);
        (p.add(MA_ARGS) as *mut CxxVec<ARG_SIZE>).write(v);
        self.armed = true;
    }
    pub(crate) fn destroy(&mut self) {
        if self.armed {
            self.armed = false;
            unsafe { realm_rs_ma_d1(self.p()) }
        }
    }
}
impl Drop for MixedArgumentsObj {
    fn drop(&mut self) {
        self.destroy()
    }
}

#[no_mangle]
unsafe extern "C" fn realm_rs_ma_d1(this: *mut u8) {
    let v = &mut *(this.add(MA_ARGS) as *mut CxxVec<ARG_SIZE>);
    let mut p = v.begin;
    while p != v.end {
        arg_destroy(p);
        p = p.add(ARG_SIZE);
    }
    v.free_storage();
}
#[no_mangle]
unsafe extern "C" fn realm_rs_ma_d0(this: *mut u8) {
    realm_rs_ma_d1(this);
    operator_delete(this, MA_SIZE);
}

extern "C-unwind" {
    #[link_name = "_ZSt28__throw_bad_array_new_lengthv"]
    fn throw_bad_array_new_length() -> !;
    #[link_name = "_ZN5mpark24throw_bad_variant_accessEv"]
    fn throw_bad_variant_access() -> !;
}

#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_is_list(this: *mut u8, n: usize) -> bool {
    arguments_verify_ndx(this, n);
    rd::<u32>(ma_arg(this, n), ARG_INDEX) == 1
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_is_null(this: *mut u8, n: usize) -> bool {
    arguments_verify_ndx(this, n);
    let a = ma_arg(this, n);
    match rd::<u32>(a, ARG_INDEX) {
        u32::MAX => throw_bad_variant_access(),
        0 => rd::<u32>(a, 0) == 0,
        _ => false,
    }
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_list(ret: *mut CxxVec<24>, this: *mut u8, n: usize) -> *mut CxxVec<24> {
    arguments_verify_ndx(this, n);
    let a = ma_arg(this, n);
    if rd::<u32>(a, ARG_INDEX) != 1 {
        throw_bad_variant_access();
    }
    mixed_vec_copy(ret, a.cast());
    ret
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_mixed(this: *mut u8, n: usize) -> Mixed {
    arguments_verify_ndx(this, n);
    // `is_argument_list(n)` (devirtualized and inlined)
    arguments_verify_ndx(this, n);
    let a = ma_arg(this, n);
    match rd::<u32>(a, ARG_INDEX) {
        u32::MAX => throw_bad_variant_access(),
        1 => throw_fmt(QErr::Arg, c"Request for scalar argument at index %1 but a list was provided", || {
            [p_u(n as u64)]
        }),
        _ => core::ptr::read_unaligned(a as *const Mixed),
    }
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_type(this: *mut u8, n: usize) -> i32 {
    realm_rs_ma_mixed(this, n).m_type as i32 - 1
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_bool(this: *mut u8, n: usize) -> bool {
    (realm_rs_ma_mixed(this, n).w[0] as u8) != 0
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_long(this: *mut u8, n: usize) -> i64 {
    realm_rs_ma_mixed(this, n).w[0] as i64
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_float(this: *mut u8, n: usize) -> f32 {
    f32::from_bits(realm_rs_ma_mixed(this, n).w[0] as u32)
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_double(this: *mut u8, n: usize) -> f64 {
    f64::from_bits(realm_rs_ma_mixed(this, n).w[0])
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_string(this: *mut u8, n: usize) -> StringData {
    let m = realm_rs_ma_mixed(this, n);
    StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_binary(this: *mut u8, n: usize) -> StringData {
    realm_rs_ma_string(this, n)
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_timestamp(this: *mut u8, n: usize) -> crate::array_timestamp::Timestamp {
    let m = realm_rs_ma_mixed(this, n);
    core::ptr::read_unaligned(m.w.as_ptr().cast())
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_object_index(this: *mut u8, n: usize) -> i64 {
    realm_rs_ma_mixed(this, n).w[0] as i64
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_objectid(this: *mut u8, n: usize) -> ObjectIdArg {
    let m = realm_rs_ma_mixed(this, n);
    core::ptr::read_unaligned(m.w.as_ptr().cast())
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_decimal(this: *mut u8, n: usize) -> Decimal128 {
    let m = realm_rs_ma_mixed(this, n);
    Decimal128 { w: m.w }
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_uuid(this: *mut u8, n: usize) -> UuidArg {
    let m = realm_rs_ma_mixed(this, n);
    core::ptr::read_unaligned(m.w.as_ptr().cast())
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_objlink(this: *mut u8, n: usize) -> ObjLink {
    let m = realm_rs_ma_mixed(this, n);
    core::ptr::read_unaligned(m.w.as_ptr().cast())
}
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_geospatial(ret: *mut u8, this: *mut u8, n: usize) -> *mut u8 {
    let m = realm_rs_ma_mixed(this, n);
    if m.m_type != 23 {
        // `REALM_UNREACHABLE()` in `Mixed::get<Geospatial>()`
        extern "C-unwind" {
            #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
            fn util_terminate(msg: *const u8, file: *const u8, line: i64, list: *mut [usize; 2]) -> !;
        }
        const MIXED_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/mixed.hpp\0");
        let mut empty = [0usize; 2];
        util_terminate(c"Unreachable code".as_ptr().cast(), MIXED_HPP.as_ptr(), 815, &mut empty);
    }
    crate::parser::qe::geo::geospatial_copy(ret, m.w[0] as *const u8);
    ret
}
