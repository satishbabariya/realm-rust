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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomPinned;
use core::mem::{offset_of, size_of};
use core::pin::{pin, Pin};

use crate::cxx::{operator_delete, PendingException};
use crate::libstdcxx::StdString;
use crate::serializer::{s_append, s_ptr, string_push_back, string_reserve, string_resize};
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

/// `std::runtime_error`: the vptr and the copy-on-write message.
#[repr(C)]
struct RuntimeError([u64; 2]);
/// `nlohmann::detail::exception`: `std::exception` (the vptr), `int id`,
/// then the `std::runtime_error m` holding the message.
#[repr(C)]
struct JsonException {
    vptr: *const u8,
    id: i32,
    m: RuntimeError,
}
/// `nlohmann::detail::parse_error`: the exception, then `std::size_t byte`.
#[repr(C)]
struct ParseError {
    base: JsonException,
    byte: usize,
}
const EX_SIZE: usize = size_of::<JsonException>();
const PARSE_ERROR_SIZE: usize = size_of::<ParseError>();
const BSON_ERROR_SIZE: usize = size_of::<RuntimeError>();
const _: () = assert!(offset_of!(JsonException, id) == 8);
const _: () = assert!(offset_of!(JsonException, m) == 16);
const _: () = assert!(EX_SIZE == 32);
const _: () = assert!(offset_of!(ParseError, byte) == 32);
const _: () = assert!(PARSE_ERROR_SIZE == 40);

/// The address point of a vtable symbol (past offset-to-top and typeinfo).
fn address_point(tv: *const u8) -> *const u8 {
    tv.wrapping_add(16)
}
fn m_of(this: *mut u8) -> *mut u8 {
    this.wrapping_add(offset_of!(JsonException, m))
}

// --- nlohmann::detail::exception and subclasses ------------------------------

/// # Safety
///
/// `this` points to a constructed json exception, not used again.
#[export_name = "_ZN8nlohmann16json_abi_v3_11_26detail9exceptionD2Ev"]
pub unsafe extern "C" fn json_exception_d2(this: *mut u8) {
    // SAFETY: the caller guarantees `this` is a constructed exception: the
    // member, then the base, are destroyed.
    unsafe {
        runtime_error_d2(m_of(this));
        std_exception_d2(this);
    }
}
/// # Safety
///
/// As [`json_exception_d2`].
#[export_name = "_ZN8nlohmann16json_abi_v3_11_26detail9exceptionD1Ev"]
pub unsafe extern "C" fn json_exception_d1(this: *mut u8) {
    // SAFETY: the caller's guarantee.
    unsafe { json_exception_d2(this) }
}
/// # Safety
///
/// `this` is a heap json exception of `EX_SIZE` bytes, not used again.
#[export_name = "_ZN8nlohmann16json_abi_v3_11_26detail9exceptionD0Ev"]
pub unsafe extern "C" fn json_exception_d0(this: *mut u8) {
    // SAFETY: the caller's guarantee.
    unsafe {
        json_exception_d2(this);
        operator_delete(this, EX_SIZE);
    }
}
/// # Safety
///
/// `this` points to a constructed json exception.
#[export_name = "_ZNK8nlohmann16json_abi_v3_11_26detail9exception4whatEv"]
pub unsafe extern "C" fn json_exception_what(this: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees `this`, so `m` is a constructed
    // `std::runtime_error`.
    unsafe { runtime_error_what(m_of(this.cast_mut())) }
}
macro_rules! subclass_dtors {
    ($($d2:ident $d1:ident $d0:ident $s2:literal $s1:literal $s0:literal $size:expr;)*) => {$(
        /// # Safety
        ///
        /// `this` points to a constructed exception, not used again.
        #[export_name = $s2]
        pub unsafe extern "C" fn $d2(this: *mut u8) {
            // SAFETY: the caller's guarantee.
            unsafe { json_exception_d2(this) }
        }
        /// # Safety
        ///
        /// `this` points to a constructed exception, not used again.
        #[export_name = $s1]
        pub unsafe extern "C" fn $d1(this: *mut u8) {
            // SAFETY: the caller's guarantee.
            unsafe { json_exception_d2(this) }
        }
        /// # Safety
        ///
        /// `this` is a heap exception of this class's size, not used again.
        #[export_name = $s0]
        pub unsafe extern "C" fn $d0(this: *mut u8) {
            // SAFETY: the caller's guarantee.
            unsafe {
                json_exception_d2(this);
                operator_delete(this, $size);
            }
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

/// Storage for one `std::string`, aligned as the C++ object.
#[repr(C, align(8))]
struct StringBuf([u8; 32]);
const _: () = assert!(size_of::<StringBuf>() == size_of::<StdString>());

/// A `std::string` built in place, destroyed when dropped only once armed
/// (so a constructor that throws leaves nothing to destroy). A local string
/// points into itself, so a slot is used only pinned (`pin!(Slot::new())`)
/// and never moves once built.
pub(crate) struct Slot {
    buf: StringBuf,
    armed: bool,
    _pin: PhantomPinned,
}
impl Slot {
    pub(crate) const fn new() -> Slot {
        Slot { buf: StringBuf([0; 32]), armed: false, _pin: PhantomPinned }
    }
    /// The fields, for in-place use.
    fn fields(self: Pin<&mut Self>) -> (*mut u8, &mut bool) {
        // SAFETY: nothing is moved out of the pinned slot; the buffer is
        // only used through its address.
        let this = unsafe { self.get_unchecked_mut() };
        ((&raw mut this.buf).cast(), &mut this.armed)
    }
    pub(crate) fn p(self: Pin<&mut Self>) -> *mut u8 {
        self.fields().0
    }
    /// Marks the slot as holding a string that something built at `p()`.
    ///
    /// # Safety
    ///
    /// A `std::string` was constructed at `p()` since the slot was last
    /// disposed.
    pub(crate) unsafe fn arm(self: Pin<&mut Self>) {
        *self.fields().1 = true;
    }
    /// `std::string(bytes)` in place, then armed.
    pub(crate) fn build(mut self: Pin<&mut Self>, bytes: &[u8]) {
        self.as_mut().dispose();
        let (p, armed) = self.fields();
        // SAFETY: the slot holds no string, so `p` is free storage for one,
        // pinned for as long as the string lives.
        unsafe { std_string_from_bytes(p, bytes) };
        *armed = true;
    }
    /// The string's bytes; empty until armed.
    pub(crate) fn bytes(&self) -> &[u8] {
        if !self.armed {
            return &[];
        }
        // SAFETY: an armed slot holds a constructed string (see `arm`).
        unsafe { &*(&raw const self.buf).cast::<StdString>() }.as_bytes()
    }
    /// The built string's address; armed slots only.
    fn built(self: Pin<&mut Self>) -> *mut u8 {
        let (p, armed) = self.fields();
        assert!(*armed, "string slot is built");
        p
    }
    /// `append(bytes)`; armed slots only.
    pub(crate) fn append(self: Pin<&mut Self>, bytes: &[u8]) {
        let p = self.built();
        // SAFETY: an armed slot holds a constructed string (see `arm`).
        unsafe { s_append(p, bytes) }
    }
    /// `push_back(c)`; armed slots only.
    pub(crate) fn push(self: Pin<&mut Self>, c: u8) {
        let p = self.built();
        // SAFETY: an armed slot holds a constructed string (see `arm`).
        unsafe { string_push_back(p, c) }
    }
    /// `resize(n, c)`, then the string's bytes for writing; armed slots only.
    pub(crate) fn resize(self: Pin<&mut Self>, n: usize, c: u8) -> &mut [u8] {
        let p = self.built();
        // SAFETY: an armed slot holds a constructed string (see `arm`); after
        // `resize` its buffer holds `n` bytes, owned by the slot, which is
        // borrowed for the slice's lifetime.
        unsafe {
            string_resize(p, n, c);
            core::slice::from_raw_parts_mut(s_ptr(p), n)
        }
    }
    /// The string's data pointer (`c_str()`); armed slots only.
    fn c_str(&self) -> *const u8 {
        self.bytes().as_ptr()
    }
    /// Destroy now (in place).
    pub(crate) fn dispose(self: Pin<&mut Self>) {
        let (p, armed) = self.fields();
        if *armed {
            *armed = false;
            // SAFETY: an armed slot holds a constructed string, destroyed once.
            unsafe { std_string_dispose(p) };
        }
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        // SAFETY: `drop` treats the slot as pinned: it is not moved.
        unsafe { Pin::new_unchecked(self) }.dispose()
    }
}

/// A `std::string` temporary, disposed when dropped. A local string points
/// into itself, so it is used only pinned (`pin!(Temp::unbuilt())`), built
/// in place before anything can unwind, and never moved.
pub(crate) struct Temp {
    buf: StringBuf,
    _pin: PhantomPinned,
}
impl Temp {
    pub(crate) fn p(self: Pin<&mut Self>) -> *mut u8 {
        // SAFETY: nothing is moved out; the buffer is used by address only.
        (&raw mut unsafe { self.get_unchecked_mut() }.buf).cast()
    }
    /// The string's bytes.
    ///
    /// # Safety
    ///
    /// A string was built at `p()`.
    pub(crate) unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: the caller guarantees a constructed string.
        unsafe { &*(&raw const self.buf).cast::<StdString>() }.as_bytes()
    }
    /// Storage for a string that `concat` (or another constructor) builds in
    /// place before the value can be dropped.
    pub(crate) const fn unbuilt() -> Temp {
        Temp { buf: StringBuf([0; 32]), _pin: PhantomPinned }
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        // SAFETY: every `Temp` is built in place right after `unbuilt()`,
        // before anything can unwind, and is dropped once, unmoved.
        unsafe { std_string_dispose((&raw mut self.buf).cast()) }
    }
}

/// nlohmann's `concat(args...)`: reserve the total, then append each.
///
/// # Safety
///
/// `out` points to writable storage for one `std::string`, holding nothing
/// to destroy; none of `parts` lies in it.
pub(crate) unsafe fn concat(out: *mut u8, parts: &[&[u8]]) {
    // SAFETY: the caller's guarantee; the string is constructed first, then
    // grown and appended to.
    unsafe {
        std_string_from_bytes(out, b"");
        string_reserve(out, parts.iter().map(|p| p.len()).sum());
        for p in parts {
            s_append(out, p);
        }
    }
}

/// The digits of `v`.
pub(crate) fn utoa(v: u64, buf: &mut [u8; 20]) -> &[u8] {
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
/// what_arg)` into the slot `w`: the arguments are built right to left
/// (`diagnostics`' empty string, the `ename` string, the name) and
/// destroyed at the end of the statement.
fn create_what(mut w: Pin<&mut Slot>, ename: &[u8], id: u64, what_arg: &[u8]) {
    let mut diag = pin!(Slot::new());
    diag.as_mut().build(b"");
    let mut en = pin!(Slot::new());
    en.as_mut().build(ename);
    let mut name = pin!(Slot::new());
    {
        let mut buf = [0u8; 20];
        let ids = utoa(id, &mut buf);
        // SAFETY: `name` is empty slot storage that stays put; the parts
        // live elsewhere. It is armed once `concat` has built it.
        unsafe {
            concat(name.as_mut().p(), &[b"[json.exception.", en.bytes(), b".", ids, b"] "]);
            name.as_mut().arm();
        }
    }
    // SAFETY: as above, for `w`.
    unsafe {
        concat(w.as_mut().p(), &[name.bytes(), diag.bytes(), what_arg]);
        w.as_mut().arm();
    }
    name.dispose();
    en.dispose();
    diag.dispose();
}

/// `JSON_THROW(type_error::create(id, what_arg, nullptr))`: the exception
/// object is built in place (the prvalue initializes it).
pub(crate) fn throw_type_error(id: u64, what_arg: &[u8]) -> ! {
    // SAFETY: the vtable and typeinfo are type_error's, `type_error_d1` its
    // destructor, and `EX_SIZE` its size.
    unsafe { throw_simple(&raw const TYPE_ERROR_TV, &raw const TYPE_ERROR_TI, type_error_d1, b"type_error", id, what_arg) }
}
/// # Safety
///
/// `tv`, `ti` and `d1` are the vtable, typeinfo and complete destructor of
/// one json exception class of `EX_SIZE` bytes.
unsafe fn throw_simple(
    tv: *const u8,
    ti: *const u8,
    d1: unsafe extern "C" fn(*mut u8),
    ename: &[u8],
    id: u64,
    what_arg: &[u8],
) -> ! {
    // SAFETY: `__cxa_allocate_exception` has no precondition.
    let ex = unsafe { PendingException::new(EX_SIZE) };
    let mut w = pin!(Slot::new());
    create_what(w.as_mut(), ename, id, what_arg);
    let p = ex.ptr().cast::<JsonException>();
    // SAFETY: `p` is fresh exception storage of `EX_SIZE` bytes: the
    // runtime_error member is built from the message, then the vptr and id
    // are set, completing the object before it is thrown.
    unsafe {
        runtime_error_c1(m_of(p.cast()), w.c_str());
        (&raw mut (*p).vptr).write(address_point(tv));
        (&raw mut (*p).id).write(id as i32);
    }
    w.as_mut().dispose();
    // SAFETY: the caller guarantees `ti` and `d1` match the object.
    unsafe { ex.throw(ti, d1) }
}

/// `JSON_THROW(ex)` for a `parse_error` (or `out_of_range`) the parser built
/// as a local: the thrown object is a copy (the `std::runtime_error` copy
/// shares the message). `m` is the local's `std::runtime_error`.
///
/// # Safety
///
/// `m` points to a constructed `std::runtime_error`.
pub(crate) unsafe fn throw_parse_error_copy(id: i32, m: *const u8, byte: usize) -> ! {
    // SAFETY: `__cxa_allocate_exception` has no precondition.
    let ex = unsafe { PendingException::new(PARSE_ERROR_SIZE) };
    let p = ex.ptr().cast::<ParseError>();
    // SAFETY: `p` is fresh exception storage for a parse_error; the caller
    // guarantees `m`. The object is complete before it is thrown with
    // parse_error's typeinfo and destructor.
    unsafe {
        runtime_error_copy(m_of(p.cast()), m);
        (&raw mut (*p).base.vptr).write(address_point(&raw const PARSE_ERROR_TV));
        (&raw mut (*p).base.id).write(id);
        (&raw mut (*p).byte).write(byte);
        ex.throw(&raw const PARSE_ERROR_TI, parse_error_d1)
    }
}
/// # Safety
///
/// `m` points to a constructed `std::runtime_error`.
pub(crate) unsafe fn throw_out_of_range_copy(id: i32, m: *const u8) -> ! {
    // SAFETY: `__cxa_allocate_exception` has no precondition.
    let ex = unsafe { PendingException::new(EX_SIZE) };
    let p = ex.ptr().cast::<JsonException>();
    // SAFETY: as in `throw_parse_error_copy`, for out_of_range.
    unsafe {
        runtime_error_copy(m_of(p.cast()), m);
        (&raw mut (*p).vptr).write(address_point(&raw const OUT_OF_RANGE_TV));
        (&raw mut (*p).id).write(id);
        ex.throw(&raw const OUT_OF_RANGE_TI, out_of_range_d1)
    }
}

// --- BsonError ---------------------------------------------------------------

/// # Safety
///
/// `this` points to a constructed `BsonError`, not used again.
unsafe extern "C" fn bson_error_d1(this: *mut u8) {
    // SAFETY: the caller's guarantee; a BsonError is a runtime_error.
    unsafe { runtime_error_d2(this) };
}
/// # Safety
///
/// `this` is a heap `BsonError`, not used again.
unsafe extern "C" fn bson_error_d0(this: *mut u8) {
    // SAFETY: the caller's guarantee.
    unsafe {
        runtime_error_d2(this);
        operator_delete(this, BSON_ERROR_SIZE);
    }
}

/// `throw BsonError(msg)`: the `std::string` parameter is built from the
/// literal, `std::runtime_error(const std::string&)` copies it, and the
/// parameter is destroyed before the throw.
pub(crate) fn throw_bson_error(msg: &[u8]) -> ! {
    // SAFETY: `__cxa_allocate_exception` has no precondition.
    let ex = unsafe { PendingException::new(BSON_ERROR_SIZE) };
    let mut s = pin!(Slot::new());
    s.as_mut().build(msg);
    let p = ex.ptr();
    // SAFETY: `p` is fresh exception storage for a BsonError; it is built
    // from the constructed string in `s`, then given BsonError's vptr, and
    // thrown with its typeinfo and destructor.
    unsafe {
        runtime_error_c1_string(p, s.as_mut().p());
        p.cast::<*const u8>().write(address_point(&raw const realm_bson_BsonError_tv));
        s.as_mut().dispose();
        ex.throw(&raw const realm_bson_BsonError_ti, bson_error_d1)
    }
}
