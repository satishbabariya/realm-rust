//! The exceptions bson.cpp throws: nlohmann's `parse_error`, `type_error`
//! and `out_of_range` (vtables and typeinfo in `rtti.s`, copied from the
//! oracle object, which is their only definer), and the file-local
//! `BsonError` (a `std::runtime_error`).
//!
//! A json exception is `{ vptr, int id, std::runtime_error m }` (32 bytes),
//! plus `std::size_t byte` for `parse_error` (40). Its `what()` text is
//! built as `exception::create` builds it, with the same temporaries, and
//! the `std::runtime_error` is libstdc++'s own, so its copy-on-write
//! message allocates exactly as the C++'s does.

use crate::cxx::{operator_delete, PendingException};
use crate::serializer::{s_append, s_bytes, s_ptr, string_reserve};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

core::arch::global_asm!(include_str!("rtti.s"), options(att_syntax));

// BsonError: file-local typeinfo and vtable, as the oracle emits them.
core::arch::global_asm!(
    r#"
    .section .rodata.realm_bson_BsonError_ts,"a"
realm_bson_BsonError_ts:
    .asciz "*N5realm4bson12_GLOBAL__N_19BsonErrorE"
    .section .data.rel.ro.realm_bson_BsonError_ti,"aw"
    .p2align 3
realm_bson_BsonError_ti:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad realm_bson_BsonError_ts
    .quad _ZTISt13runtime_error
    .section .data.rel.ro.realm_bson_BsonError_tv,"aw"
    .p2align 3
realm_bson_BsonError_tv:
    .quad 0
    .quad realm_bson_BsonError_ti
    .quad {d1}
    .quad {d0}
    .quad _ZNKSt13runtime_error4whatEv
    .text
"#,
    d1 = sym bson_error_d1,
    d0 = sym bson_error_d0,
    options(att_syntax)
);

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZNSt13runtime_errorD2Ev"]
    fn runtime_error_d2(this: *mut u8);
    #[link_name = "_ZNKSt13runtime_error4whatEv"]
    fn runtime_error_what(this: *const u8) -> *const u8;
    #[link_name = "_ZNSt9exceptionD2Ev"]
    fn std_exception_d2(this: *mut u8);
    #[link_name = "_ZNSt13runtime_errorC1ERKS_"]
    fn runtime_error_copy(this: *mut u8, other: *const u8);
    static realm_bson_BsonError_ti: u8;
    static realm_bson_BsonError_tv: u8;
    #[link_name = "_ZTIN8nlohmann16json_abi_v3_11_26detail10type_errorE"]
    static TYPE_ERROR_TI: u8;
    #[link_name = "_ZTVN8nlohmann16json_abi_v3_11_26detail10type_errorE"]
    static TYPE_ERROR_TV: u8;
    #[link_name = "_ZTIN8nlohmann16json_abi_v3_11_26detail11parse_errorE"]
    static PARSE_ERROR_TI: u8;
    #[link_name = "_ZTVN8nlohmann16json_abi_v3_11_26detail11parse_errorE"]
    static PARSE_ERROR_TV: u8;
    #[link_name = "_ZTIN8nlohmann16json_abi_v3_11_26detail12out_of_rangeE"]
    static OUT_OF_RANGE_TI: u8;
    #[link_name = "_ZTVN8nlohmann16json_abi_v3_11_26detail12out_of_rangeE"]
    static OUT_OF_RANGE_TV: u8;
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn runtime_error_c1(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn runtime_error_c1_string(this: *mut u8, what: *const u8);
}

const EX_M: usize = 16;
const EX_SIZE: usize = 32;
const PARSE_ERROR_BYTE: usize = 32;
const PARSE_ERROR_SIZE: usize = 40;

// --- nlohmann::detail::exception and subclasses ------------------------------

#[export_name = "_ZN8nlohmann16json_abi_v3_11_26detail9exceptionD2Ev"]
pub unsafe extern "C" fn json_exception_d2(this: *mut u8) {
    runtime_error_d2(this.add(EX_M));
    std_exception_d2(this);
}
#[export_name = "_ZN8nlohmann16json_abi_v3_11_26detail9exceptionD1Ev"]
pub unsafe extern "C" fn json_exception_d1(this: *mut u8) {
    json_exception_d2(this)
}
#[export_name = "_ZN8nlohmann16json_abi_v3_11_26detail9exceptionD0Ev"]
pub unsafe extern "C" fn json_exception_d0(this: *mut u8) {
    json_exception_d2(this);
    operator_delete(this, EX_SIZE);
}
#[export_name = "_ZNK8nlohmann16json_abi_v3_11_26detail9exception4whatEv"]
pub unsafe extern "C" fn json_exception_what(this: *const u8) -> *const u8 {
    runtime_error_what(this.add(EX_M))
}
macro_rules! subclass_dtors {
    ($($d2:ident $d1:ident $d0:ident $s2:literal $s1:literal $s0:literal $size:expr;)*) => {$(
        #[export_name = $s2]
        pub unsafe extern "C" fn $d2(this: *mut u8) {
            json_exception_d2(this)
        }
        #[export_name = $s1]
        pub unsafe extern "C" fn $d1(this: *mut u8) {
            json_exception_d2(this)
        }
        #[export_name = $s0]
        pub unsafe extern "C" fn $d0(this: *mut u8) {
            json_exception_d2(this);
            operator_delete(this, $size);
        }
    )*};
}
subclass_dtors! {
    type_error_d2 type_error_d1 type_error_d0
        "_ZN8nlohmann16json_abi_v3_11_26detail10type_errorD2Ev"
        "_ZN8nlohmann16json_abi_v3_11_26detail10type_errorD1Ev"
        "_ZN8nlohmann16json_abi_v3_11_26detail10type_errorD0Ev" EX_SIZE;
    parse_error_d2 parse_error_d1 parse_error_d0
        "_ZN8nlohmann16json_abi_v3_11_26detail11parse_errorD2Ev"
        "_ZN8nlohmann16json_abi_v3_11_26detail11parse_errorD1Ev"
        "_ZN8nlohmann16json_abi_v3_11_26detail11parse_errorD0Ev" PARSE_ERROR_SIZE;
    out_of_range_d2 out_of_range_d1 out_of_range_d0
        "_ZN8nlohmann16json_abi_v3_11_26detail12out_of_rangeD2Ev"
        "_ZN8nlohmann16json_abi_v3_11_26detail12out_of_rangeD1Ev"
        "_ZN8nlohmann16json_abi_v3_11_26detail12out_of_rangeD0Ev" EX_SIZE;
}

// --- message construction ----------------------------------------------------

/// A `std::string` built in place, destroyed when dropped only once armed
/// (so a constructor that throws leaves nothing to destroy). Never moved
/// after it is built.
pub(crate) struct Slot([u64; 4], pub(crate) bool);
impl Slot {
    pub(crate) const fn new() -> Slot {
        Slot([0; 4], false)
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    pub(crate) fn arm(&mut self) {
        self.1 = true;
    }
    /// `std::string(bytes)` in place, then armed.
    pub(crate) unsafe fn build(&mut self, bytes: &[u8]) {
        std_string_from_bytes(self.p(), bytes);
        self.arm();
    }
    pub(crate) unsafe fn bytes<'a>(&self) -> &'a [u8] {
        s_bytes(self.0.as_ptr().cast())
    }
    /// Destroy now (in place).
    pub(crate) unsafe fn dispose(&mut self) {
        if self.1 {
            self.1 = false;
            std_string_dispose(self.p());
        }
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        unsafe { self.dispose() }
    }
}

/// A `std::string` temporary, disposed when dropped. A local string points
/// into itself, so it is always built in place (see `Temp::unbuilt`) and
/// never moved.
pub(crate) struct Temp([u64; 4]);
impl Temp {
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    pub(crate) unsafe fn bytes<'a>(&self) -> &'a [u8] {
        s_bytes(self.0.as_ptr().cast())
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.p()) }
    }
}
impl Temp {
    /// Storage for a string that `concat` (or another constructor) builds in
    /// place before the value can be dropped.
    pub(crate) const fn unbuilt() -> Temp {
        Temp([0; 4])
    }
}

/// nlohmann's `concat(args...)`: reserve the total, then append each.
pub(crate) unsafe fn concat(out: *mut u8, parts: &[&[u8]]) {
    std_string_from_bytes(out, b"");
    string_reserve(out, parts.iter().map(|p| p.len()).sum());
    for p in parts {
        s_append(out, p);
    }
}

fn utoa(v: u64, buf: &mut [u8; 20]) -> &[u8] {
    let mut i = buf.len();
    let mut v = v;
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    &buf[i..]
}

/// `exception::create`'s `w = concat(name(ename, id), diagnostics(nullptr),
/// what_arg)` into the uninitialized `w`: the arguments are built right to
/// left (`diagnostics`' empty string, the `ename` string, the name) and
/// destroyed at the end of the statement.
unsafe fn create_what(w: *mut u8, ename: &[u8], id: u64, what_arg: &[u8]) {
    let mut diag = Slot::new();
    diag.build(b"");
    let mut en = Slot::new();
    en.build(ename);
    let mut name = Slot::new();
    {
        let mut buf = [0u8; 20];
        let ids = utoa(id, &mut buf);
        concat(name.p(), &[b"[json.exception.", en.bytes(), b".", ids, b"] "]);
        name.arm();
    }
    concat(w, &[name.bytes(), diag.bytes(), what_arg]);
    name.dispose();
    en.dispose();
    diag.dispose();
}

/// `JSON_THROW(type_error::create(id, what_arg, nullptr))`: the exception
/// object is built in place (the prvalue initializes it).
pub(crate) unsafe fn throw_type_error(id: u64, what_arg: &[u8]) -> ! {
    throw_simple(&TYPE_ERROR_TV, &TYPE_ERROR_TI, type_error_d1, b"type_error", id, what_arg)
}
unsafe fn throw_simple(
    tv: &u8,
    ti: &u8,
    d1: unsafe extern "C" fn(*mut u8),
    ename: &[u8],
    id: u64,
    what_arg: &[u8],
) -> ! {
    let ex = PendingException::new(EX_SIZE);
    let mut w = Slot::new();
    create_what(w.p(), ename, id, what_arg);
    w.arm();
    let p = ex.ptr();
    runtime_error_c1(p.add(EX_M), s_ptr(w.p()));
    (p as *mut *const u8).write((tv as *const u8).add(16));
    (p.add(8) as *mut i32).write(id as i32);
    w.dispose();
    ex.throw(ti, d1)
}

/// `JSON_THROW(ex)` for a `parse_error` (or `out_of_range`) the parser built
/// as a local: the thrown object is a copy (the `std::runtime_error` copy
/// shares the message). `m` is the local's `std::runtime_error`.
pub(crate) unsafe fn throw_parse_error_copy(id: i32, m: *const u8, byte: usize) -> ! {
    let ex = PendingException::new(PARSE_ERROR_SIZE);
    let p = ex.ptr();
    runtime_error_copy(p.add(EX_M), m);
    (p as *mut *const u8).write((&PARSE_ERROR_TV as *const u8).add(16));
    (p.add(8) as *mut i32).write(id);
    (p.add(PARSE_ERROR_BYTE) as *mut usize).write(byte);
    ex.throw(&PARSE_ERROR_TI, parse_error_d1)
}
pub(crate) unsafe fn throw_out_of_range_copy(id: i32, m: *const u8) -> ! {
    let ex = PendingException::new(EX_SIZE);
    let p = ex.ptr();
    runtime_error_copy(p.add(EX_M), m);
    (p as *mut *const u8).write((&OUT_OF_RANGE_TV as *const u8).add(16));
    (p.add(8) as *mut i32).write(id);
    ex.throw(&OUT_OF_RANGE_TI, out_of_range_d1)
}

// --- BsonError ---------------------------------------------------------------

unsafe extern "C" fn bson_error_d1(this: *mut u8) {
    runtime_error_d2(this);
}
unsafe extern "C" fn bson_error_d0(this: *mut u8) {
    runtime_error_d2(this);
    operator_delete(this, 16);
}

/// `throw BsonError(msg)`: the `std::string` parameter is built from the
/// literal, `std::runtime_error(const std::string&)` copies it, and the
/// parameter is destroyed before the throw.
pub(crate) unsafe fn throw_bson_error(msg: &[u8]) -> ! {
    let ex = PendingException::new(16);
    let mut s = Slot::new();
    s.build(msg);
    let p = ex.ptr();
    runtime_error_c1_string(p, s.p());
    (p as *mut *const u8).write((&realm_bson_BsonError_tv as *const u8).add(16));
    s.dispose();
    ex.throw(&realm_bson_BsonError_ti, bson_error_d1)
}
