//! `query_parser::Arguments`, the anonymous `MixedArguments`, and
//! `ParserDriver::get_arg_for_*`.

//!
//! An "`Arguments`" in the `# Safety` sections is a live object of a class
//! derived from `query_parser::Arguments`.

use super::*;
use crate::abi::decimal::Decimal128;
use crate::obj::{mixed_int, mixed_key, mixed_link, mixed_null, mixed_string, mixed_timestamp, ObjLink};
use crate::query::q_build::{ObjectIdArg, UuidArg};
use crate::libstdcxx::StdVec;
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
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_bool(a: *mut u8, n: usize) -> bool {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> bool>(a, A_BOOL)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_long(a: *mut u8, n: usize) -> i64 {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> i64>(a, A_LONG)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_float(a: *mut u8, n: usize) -> f32 {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> f32>(a, A_FLOAT)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_double(a: *mut u8, n: usize) -> f64 {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> f64>(a, A_DOUBLE)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_string(a: *mut u8, n: usize) -> StringData {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> StringData>(a, A_STRING)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_binary(a: *mut u8, n: usize) -> StringData {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> StringData>(a, A_BINARY)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_timestamp(a: *mut u8, n: usize) -> crate::array_timestamp::Timestamp {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> crate::array_timestamp::Timestamp>(a, A_TIMESTAMP)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_object_index(a: *mut u8, n: usize) -> i64 {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> i64>(a, A_OBJECT_INDEX)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_objectid(a: *mut u8, n: usize) -> ObjectIdArg {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> ObjectIdArg>(a, A_OBJECTID)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_decimal(a: *mut u8, n: usize) -> Decimal128 {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> Decimal128>(a, A_DECIMAL)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_uuid(a: *mut u8, n: usize) -> UuidArg {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> UuidArg>(a, A_UUID)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_objlink(a: *mut u8, n: usize) -> ObjLink {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> ObjLink>(a, A_OBJLINK)(a, n)
    }
}
/// `Geospatial geospatial_for_argument(n)` into `ret` (uninitialized).
///
/// # Safety
///
/// `ret` is storage for the returned value; `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_geospatial(ret: *mut u8, a: *mut u8, n: usize) {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, *mut u8, usize) -> *mut u8>(a, A_GEOSPATIAL)(ret, a, n);
    }
}
/// `std::vector<Mixed> list_for_argument(n)` into `ret` (uninitialized).
///
/// # Safety
///
/// `ret` is storage for the returned value; `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_list(ret: *mut CxxVec<24>, a: *mut u8, n: usize) {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut CxxVec<24>, *mut u8, usize) -> *mut CxxVec<24>>(a, A_LIST)(ret, a, n);
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_is_null(a: *mut u8, n: usize) -> bool {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> bool>(a, A_IS_NULL)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_is_list(a: *mut u8, n: usize) -> bool {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> bool>(a, A_IS_LIST)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_type(a: *mut u8, n: usize) -> i32 {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> i32>(a, A_TYPE)(a, n)
    }
}
/// # Safety
///
/// `a` is an `Arguments` and `n` an argument index (the callee checks it).
pub(crate) unsafe fn a_mixed(a: *mut u8, n: usize) -> Mixed {
    // SAFETY: the caller's contract; the slot holds the method of this signature.
    unsafe {
        vf::<unsafe extern "C-unwind" fn(*mut u8, usize) -> Mixed>(a, A_MIXED)(a, n)
    }
}

/// `void Arguments::verify_ndx(size_t ndx) const`: the message is built
/// before the exception is allocated.
///
/// # Safety
///
/// `this` points to an `Arguments`.
#[export_name = "_ZNK5realm12query_parser9Arguments10verify_ndxEm"]
pub unsafe extern "C-unwind" fn arguments_verify_ndx(this: *const u8, ndx: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// `try { f(); } catch (const std::exception&) {}`: `true` if caught.
fn catch_std_exception<F: FnOnce()>(f: F) -> bool {
    // SAFETY: the handler ignores the exception object.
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
    // SAFETY: the 12 bytes of an ObjectId fit in the 16-byte payload.
    unsafe { core::ptr::write_unaligned(m.w.as_mut_ptr().cast::<ObjectIdArg>(), o) };
    m
}
pub(crate) fn mixed_uuid(u: UuidArg) -> Mixed {
    let mut m = Mixed { m_type: (TYPE_UUID + 1) as u32, _pad: 0, w: [0; 2] };
    // SAFETY: the 16 bytes of a UUID fill the payload.
    unsafe { core::ptr::write_unaligned(m.w.as_mut_ptr().cast::<UuidArg>(), u) };
    m
}
pub(crate) fn mixed_dec(d: Decimal128) -> Mixed {
    crate::query_expression::columns::mixed_decimal(d.w)
}
fn st(s: crate::string_data::StringData) -> crate::array_string_short::StringData {
    crate::array_string_short::StringData { data: s.data, size: s.size }
}

/// `Mixed Arguments::mixed_for_argument(size_t arg_no)`
///
/// # Safety
///
/// `this` points to an `Arguments`.
#[export_name = "_ZN5realm12query_parser9Arguments18mixed_for_argumentEm"]
pub unsafe extern "C-unwind" fn arguments_mixed_for_argument(this: *mut u8, n: usize) -> Mixed {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

// --- ParserDriver::get_arg_for_* ---------------------------------------------

/// `PathElement ParserDriver::get_arg_for_index(const std::string& i)`
///
/// # Safety
///
/// `ret` is storage for the returned `PathElement`, `drv` points to a live
/// `ParserDriver` and `i` to a live `std::string` naming an argument.
#[export_name = "_ZN5realm12query_parser12ParserDriver17get_arg_for_indexERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_arg_for_index(ret: *mut u8, drv: *mut u8, i: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// `std::string ParserDriver::get_arg_for_key_path(const std::string& i)`
///
/// # Safety
///
/// `ret` is storage for the returned `std::string`, `drv` points to a live
/// `ParserDriver` and `i` to a live `std::string` naming an argument.
#[export_name = "_ZN5realm12query_parser12ParserDriver20get_arg_for_key_pathERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_arg_for_key_path(ret: *mut u8, drv: *mut u8, i: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

/// `double ParserDriver::get_arg_for_coordinate(const std::string& str)`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `s` to a live `std::string`
/// naming an argument.
#[export_name = "_ZN5realm12query_parser12ParserDriver22get_arg_for_coordinateERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn get_arg_for_coordinate(drv: *mut u8, s: *const u8) -> f64 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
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
}

// --- MixedArguments ----------------------------------------------------------

/// `MixedArguments::Arg`, `mpark::variant<Mixed, std::vector<Mixed>>`: 24
/// bytes of storage, then the index (`u32::MAX` when valueless).
#[repr(C)]
pub(crate) struct Arg {
    value: ArgValue,
    index: u32,
}
#[repr(C)]
union ArgValue {
    mixed: Mixed,
    list: core::mem::ManuallyDrop<StdVec<Mixed>>,
}
const ARG_VALUELESS: u32 = u32::MAX;
const _: () = {
    assert!(core::mem::size_of::<Arg>() == 0x20 && core::mem::align_of::<Arg>() == 8);
    assert!(core::mem::offset_of!(Arg, value) == 0 && core::mem::offset_of!(Arg, index) == 0x18);
    assert!(core::mem::size_of::<ArgValue>() == 24);
};
// SAFETY: an `Arg` holds a `Mixed` (plain data) or a vector's three
// pointers into its own heap block; no part points into the `Arg` itself.
unsafe impl crate::libstdcxx::Movable for Arg {}

impl Arg {
    /// The `Mixed` alternative, or `None` for a list or a valueless variant.
    fn mixed(&self) -> Option<Mixed> {
        if self.index == 0 {
            // SAFETY: index 0 is the `Mixed` alternative. (Not read otherwise:
            // a valueless variant's storage may be uninitialized.)
            Some(unsafe { self.value.mixed })
        } else {
            None
        }
    }
    /// The list alternative (any index other than 0 and valueless, as
    /// `mpark::variant`'s destructor treats it).
    fn list(&self) -> Option<&StdVec<Mixed>> {
        // SAFETY: every other index is the vector alternative.
        (self.index != 0 && self.index != ARG_VALUELESS).then(|| unsafe { &*self.value.list })
    }
    /// The variant's copy constructor; a list is copied with a buffer of
    /// exactly its size.
    fn copy(&self) -> Arg {
        match (self.mixed(), self.list()) {
            (Some(m), _) => Arg { value: ArgValue { mixed: m }, index: 0 },
            (None, Some(l)) => {
                Arg { value: ArgValue { list: core::mem::ManuallyDrop::new(mixed_vec_copy(l)) }, index: 1 } // Throws
            }
            _ => Arg { value: ArgValue { mixed: mixed_null() }, index: ARG_VALUELESS },
        }
    }
    /// `~variant()`: frees a list's buffer.
    fn destroy(&mut self) {
        if self.list().is_some() {
            // SAFETY: the list alternative is held, and is not used again.
            unsafe { core::mem::ManuallyDrop::take(&mut self.value.list) }.free();
            self.index = ARG_VALUELESS;
        }
    }
}

/// `std::vector<Mixed>(src)`: a buffer of exactly `src.len()` elements.
fn mixed_vec_copy(src: &StdVec<Mixed>) -> StdVec<Mixed> {
    let mut v = StdVec::EMPTY;
    v.reserve(src.len()); // Throws
    for m in src.as_slice() {
        v.push(*m);
    }
    v
}

/// `std::vector<Arg>(src)`: each variant copy-constructed in turn; the
/// built ones are destroyed if a copy throws.
fn args_copy(src: &StdVec<Arg>) -> StdVec<Arg> {
    struct G(StdVec<Arg>);
    impl Drop for G {
        fn drop(&mut self) {
            args_destroy(&mut self.0);
        }
    }
    let mut g = G(StdVec::EMPTY);
    g.0.reserve(src.len()); // Throws
    for a in src.as_slice() {
        g.0.emplace_back(|| a.copy()); // Throws
    }
    core::mem::replace(&mut g.0, StdVec::EMPTY)
}

/// `~vector<Arg>()`
fn args_destroy(v: &mut StdVec<Arg>) {
    for a in v.as_mut_slice() {
        a.destroy();
    }
    v.free();
}

/// The anonymous `MixedArguments` (driver.cpp): `Arguments` plus `m_args`.
#[repr(C)]
struct MixedArguments {
    vptr: *const u8,
    count: usize,
    args: StdVec<Arg>,
}
const MA_SIZE: usize = core::mem::size_of::<MixedArguments>();
const _: () = {
    assert!(core::mem::offset_of!(MixedArguments, vptr) == 0);
    assert!(core::mem::offset_of!(MixedArguments, count) == A_COUNT);
    assert!(core::mem::offset_of!(MixedArguments, args) == 0x10);
    assert!(MA_SIZE == 0x28);
};
impl MixedArguments {
    /// A new object over `args`, with the vptr set.
    fn new(args: StdVec<Arg>) -> Self {
        // SAFETY: only the address of the vtable is taken.
        let vptr = unsafe { realm_rs_mixed_arguments_vt.as_ptr().add(2) }.cast();
        MixedArguments { vptr, count: args.len(), args }
    }
    /// `m_args.at(n)` after `verify_ndx(n)`.
    fn arg(&self, n: usize) -> &Arg {
        &self.args.as_slice()[n]
    }
}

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

/// The `MixedArguments` at `this`.
///
/// # Safety
///
/// `this` points to a live `MixedArguments` that nothing mutates while the
/// reference is used.
unsafe fn ma<'a>(this: *const u8) -> &'a MixedArguments {
    // SAFETY: the caller's contract.
    unsafe { &*this.cast::<MixedArguments>() }
}

/// `MixedArguments` on the stack.
pub(crate) struct MixedArgumentsObj(Option<MixedArguments>);
impl MixedArgumentsObj {
    pub(crate) fn new() -> Self {
        MixedArgumentsObj(None)
    }
    /// The `Arguments&` to pass on. Panics before construction.
    pub(crate) fn p(&mut self) -> *mut u8 {
        let a: &mut MixedArguments = self.0.as_mut().expect("constructed");
        (a as *mut MixedArguments).cast()
    }
    /// `MixedArguments(const std::vector<Arg>& args)`
    ///
    /// # Safety
    ///
    /// `args` points to a live `std::vector<MixedArguments::Arg>`.
    pub(crate) unsafe fn construct(&mut self, args: *const CxxVec<{ core::mem::size_of::<Arg>() }>) {
        // SAFETY: the caller's contract; `Arg` is the element's layout.
        let src = unsafe { &*args.cast::<StdVec<Arg>>() };
        self.0 = Some(MixedArguments::new(args_copy(src))); // Throws
    }
    /// `MixedArguments(const std::vector<Mixed>& args)`: `m_args` reserved,
    /// then each Mixed pushed as an `Arg`.
    ///
    /// # Safety
    ///
    /// `args` points to a live `std::vector<Mixed>`.
    pub(crate) unsafe fn construct_from_mixed(&mut self, args: *const CxxVec<24>) {
        // SAFETY: the caller's contract.
        let src = unsafe { &*args.cast::<StdVec<Mixed>>() };
        let mut v = StdVec::<Arg>::EMPTY;
        v.reserve(src.len()); // Throws
        for m in src.as_slice() {
            v.push(Arg { value: ArgValue { mixed: *m }, index: 0 });
        }
        self.0 = Some(MixedArguments::new(v));
    }
    pub(crate) fn destroy(&mut self) {
        if let Some(mut a) = self.0.take() {
            args_destroy(&mut a.args);
        }
    }
}
impl Drop for MixedArgumentsObj {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `~MixedArguments()` (D1)
///
/// # Safety
///
/// `this` points to a live `MixedArguments` that is not used afterwards.
#[no_mangle]
unsafe extern "C" fn realm_rs_ma_d1(this: *mut u8) {
    // SAFETY: the caller's contract.
    args_destroy(unsafe { &mut (*this.cast::<MixedArguments>()).args });
}
/// `~MixedArguments()` (D0)
///
/// # Safety
///
/// As for [`realm_rs_ma_d1`], and `this` was allocated by `new`.
#[no_mangle]
unsafe extern "C" fn realm_rs_ma_d0(this: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe {
        realm_rs_ma_d1(this);
        operator_delete(this, MA_SIZE);
    }
}

/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_is_list(this: *mut u8, n: usize) -> bool {
    // SAFETY: the caller's contract; `verify_ndx` throws for a bad index.
    unsafe {
        arguments_verify_ndx(this, n);
        ma(this).arg(n).index == 1
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_is_null(this: *mut u8, n: usize) -> bool {
    // SAFETY: the caller's contract; `verify_ndx` throws for a bad index.
    let a = unsafe {
        arguments_verify_ndx(this, n);
        ma(this).arg(n)
    };
    match a.mixed() {
        _ if a.index == ARG_VALUELESS => super::linkage::throw_bad_variant_access(),
        Some(m) => m.m_type == 0,
        None => false,
    }
}
/// # Safety
///
/// `ret` is storage for the returned vector; `this` points to a live
/// `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_list(ret: *mut CxxVec<24>, this: *mut u8, n: usize) -> *mut CxxVec<24> {
    // SAFETY: the caller's contract; `verify_ndx` throws for a bad index.
    let a = unsafe {
        arguments_verify_ndx(this, n);
        ma(this).arg(n)
    };
    if a.index != 1 {
        super::linkage::throw_bad_variant_access();
    }
    let v = mixed_vec_copy(a.list().expect("index 1 is the list")); // Throws
    // SAFETY: `ret` is storage for the returned vector.
    unsafe { ret.cast::<StdVec<Mixed>>().write(v) };
    ret
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_mixed(this: *mut u8, n: usize) -> Mixed {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        arguments_verify_ndx(this, n);
        // `is_argument_list(n)` (devirtualized and inlined)
        arguments_verify_ndx(this, n);
        let a = ma(this).arg(n);
        match a.index {
            ARG_VALUELESS => super::linkage::throw_bad_variant_access(),
            1 => throw_fmt(QErr::Arg, c"Request for scalar argument at index %1 but a list was provided", || {
                [p_u(n as u64)]
            }),
            // An index other than 0 does not occur; C++ reads the storage as a `Mixed`.
            _ => a.mixed().unwrap_or_else(|| core::ptr::read_unaligned((a as *const Arg).cast::<Mixed>())),
        }
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_type(this: *mut u8, n: usize) -> i32 {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        realm_rs_ma_mixed(this, n).m_type as i32 - 1
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_bool(this: *mut u8, n: usize) -> bool {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        (realm_rs_ma_mixed(this, n).w[0] as u8) != 0
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_long(this: *mut u8, n: usize) -> i64 {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        realm_rs_ma_mixed(this, n).w[0] as i64
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_float(this: *mut u8, n: usize) -> f32 {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        f32::from_bits(realm_rs_ma_mixed(this, n).w[0] as u32)
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_double(this: *mut u8, n: usize) -> f64 {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        f64::from_bits(realm_rs_ma_mixed(this, n).w[0])
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_string(this: *mut u8, n: usize) -> StringData {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        let m = realm_rs_ma_mixed(this, n);
        StringData { data: m.w[0] as *const u8, size: m.w[1] as usize }
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_binary(this: *mut u8, n: usize) -> StringData {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        realm_rs_ma_string(this, n)
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_timestamp(this: *mut u8, n: usize) -> crate::array_timestamp::Timestamp {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        let m = realm_rs_ma_mixed(this, n);
        core::ptr::read_unaligned(m.w.as_ptr().cast())
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_object_index(this: *mut u8, n: usize) -> i64 {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        realm_rs_ma_mixed(this, n).w[0] as i64
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_objectid(this: *mut u8, n: usize) -> ObjectIdArg {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        let m = realm_rs_ma_mixed(this, n);
        core::ptr::read_unaligned(m.w.as_ptr().cast())
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_decimal(this: *mut u8, n: usize) -> Decimal128 {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        let m = realm_rs_ma_mixed(this, n);
        Decimal128 { w: m.w }
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_uuid(this: *mut u8, n: usize) -> UuidArg {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        let m = realm_rs_ma_mixed(this, n);
        core::ptr::read_unaligned(m.w.as_ptr().cast())
    }
}
/// # Safety
///
/// `this` points to a live `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_objlink(this: *mut u8, n: usize) -> ObjLink {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        let m = realm_rs_ma_mixed(this, n);
        core::ptr::read_unaligned(m.w.as_ptr().cast())
    }
}
/// # Safety
///
/// `ret` is storage for the returned `Geospatial`; `this` points to a live
/// `MixedArguments`.
#[no_mangle]
unsafe extern "C-unwind" fn realm_rs_ma_geospatial(ret: *mut u8, this: *mut u8, n: usize) -> *mut u8 {
    // SAFETY: the caller's contract; the payload is read as the type asked for, as
    // `Mixed::get<T>()` does.
    unsafe {
        let m = realm_rs_ma_mixed(this, n);
        if m.m_type != 23 {
            // `REALM_UNREACHABLE()` in `Mixed::get<Geospatial>()`
            use crate::terminate::terminate as util_terminate;
            const MIXED_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/mixed.hpp\0");
            let mut empty = [0usize; 2];
            util_terminate(c"Unreachable code".as_ptr().cast(), MIXED_HPP.as_ptr(), 815, &mut empty);
        }
        crate::parser::qe::geo::geospatial_copy(ret, m.w[0] as *const u8);
        ret
    }
}
