//! `realm/parser/driver.cpp`: the parse tree's visitors, `ParserDriver`,
//! `Arguments`, and `Table::query(...)`.
//!
//! The parse tree is built by the bison actions (`query_bison.rs`) out of
//! C++-layout nodes; this module walks it and builds the `Query` and its
//! `Subexpr` trees (`parser/qe`).

//!
//! In the `# Safety` sections, "the driver" is a live `ParserDriver` whose
//! base table is set.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

pub use crate::types::StringView;
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::{operator_delete, PendingException};
use crate::db::{format_into, p_bytes, p_string, p_uint, Printable};
use crate::query_engine::{rd, wr, CxxVec, LocalString, StringGuard, TableRef};
use crate::serializer::{s_append, s_bytes, s_ptr};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

pub(crate) mod args;
mod cmp;
mod cols;
mod logical;
pub(crate) mod nodes;
mod paths;
mod constants;
pub(crate) mod geo;
mod ordering;
pub(crate) mod linkage;
pub(crate) use linkage::string_m_assign;

pub(crate) use args::*;
use crate::parser::query_bison::{
    parser_c1, parser_call, parser_d1, set_debug_level as parser_set_debug_level,
};
use crate::parser::query_flex::{
    kp_scan_begin as scan_begin, kp_yylex_destroy as yylex_destroy, kp_yylex_init as yylex_init,
};

// --- ParserDriver ------------------------------------------------------------

pub(crate) const D_STATE: usize = 0x00;
pub(crate) const D_RESULT: usize = 0x30;
pub(crate) const D_ORDERING: usize = 0x38;
pub(crate) const D_BASE_TABLE: usize = 0x40;
pub(crate) const D_ARGS: usize = 0x50;
pub(crate) const D_MAPPING: usize = 0x58;
pub(crate) const D_PARSE_NODES: usize = 0xc8;
pub(crate) const D_SCANNER: usize = 0xe0;
pub(crate) const D_PARSE_BUFFER: usize = 0xe8;
pub(crate) const D_ERROR_STRING: usize = 0x108;
pub(crate) const D_SCAN_BUFFER: usize = 0x128;
pub(crate) const D_PARSE_ERROR: usize = 0x130;
pub(crate) const D_SIZE: usize = 0x138;
const _: () = assert!(D_MAPPING + crate::parser::keypath_mapping::KPM_SIZE == D_PARSE_NODES);

/// `yy::parser` on the stack.
const PARSER_SIZE: usize = 0x40;

// Virtual slots (from the vptr).
pub(crate) const VS_D0: usize = 0x08;
/// `QueryNode::visit(ParserDriver*)`
pub(crate) const VS_QUERY_VISIT: usize = 0x10;
/// `QueryNode::canonicalize()`
pub(crate) const VS_CANONICALIZE: usize = 0x18;
/// `ExpressionNode::is_constant()`, `is_list()`, `visit(ParserDriver*, DataType)`
pub(crate) const VS_IS_CONSTANT: usize = 0x10;
pub(crate) const VS_IS_LIST: usize = 0x18;
pub(crate) const VS_EXPR_VISIT: usize = 0x20;

// Error codes.
pub(crate) const CODE_INVALID_QUERY: i32 = 1009;
pub(crate) const CODE_SYNTAX: i32 = 3008;
pub(crate) const CODE_INVALID_QUERY_ARG: i32 = 3015;

extern "C-unwind" {
    fn __cxa_bad_typeid() -> !;
}
extern "C" {
    fn __dynamic_cast(p: *const u8, src: *const u8, dst: *const u8, hint: isize) -> *mut u8;
    fn strtol(s: *const u8, end: *mut *mut u8, base: i32) -> i64;
}

/// Calls through the vtable of `obj`.
///
/// # Safety
///
/// `obj` points to a live polymorphic object and slot `slot` of its vtable
/// holds a function of type `F` (a fn pointer type).
#[inline(always)]
pub(crate) unsafe fn vf<F: Copy>(obj: *const u8, slot: usize) -> F {
    // SAFETY: the caller's contract; `F` has the size of a fn pointer.
    unsafe {
        let p = crate::query_engine::vfn(obj, slot);
        core::mem::transmute_copy(&p)
    }
}

/// `delete p` through the virtual deleting destructor (null is a no-op).
///
/// # Safety
///
/// `p` is null or a polymorphic object allocated by `new` that is not used
/// afterwards.
pub(crate) unsafe fn vdelete(p: *mut u8) {
    // SAFETY: the caller's contract; slot `VS_D0` is the deleting destructor.
    unsafe {
        if !p.is_null() {
            vf::<unsafe extern "C-unwind" fn(*mut u8)>(p, VS_D0)(p)
        }
    }
}

/// Deletes a `unique_ptr<T>` slot's pointee on scope exit.
pub(crate) struct UPtr(*mut u8);
impl UPtr {
    /// An empty slot.
    pub(crate) fn null() -> Self {
        UPtr(core::ptr::null_mut())
    }
    /// Owns `p`.
    ///
    /// # Safety
    ///
    /// `p` is null or a polymorphic object allocated by `new` that nothing
    /// else deletes.
    pub(crate) unsafe fn new(p: *mut u8) -> Self {
        UPtr(p)
    }
    pub(crate) fn take(&mut self) -> *mut u8 {
        core::mem::replace(&mut self.0, core::ptr::null_mut())
    }
    /// The slot, for a callee that stores an owned object (or null) in it.
    pub(crate) fn slot(&mut self) -> *mut *mut u8 {
        &raw mut self.0
    }
}
impl Drop for UPtr {
    fn drop(&mut self) {
        // SAFETY: `new`'s contract; whatever was stored through `slot` is
        // owned too.
        unsafe { vdelete(self.0) }
    }
}

/// A `Query` built in place in this buffer; destroyed on scope exit unless
/// moved out with `disarm()`.
pub(crate) struct QueryObj {
    pub(crate) buf: [u64; L::Query_SIZE / 8],
    armed: bool,
}
impl QueryObj {
    pub(crate) fn new() -> Self {
        QueryObj { buf: [0; L::Query_SIZE / 8], armed: false }
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    /// From now on the buffer is destroyed as a `Query`.
    ///
    /// # Safety
    ///
    /// A `Query` has been constructed in the buffer and nothing else
    /// destroys it.
    pub(crate) unsafe fn arm(&mut self) {
        self.armed = true;
    }
    pub(crate) fn destroy(&mut self) {
        if self.armed {
            self.armed = false;
            // SAFETY: `arm`'s contract: the buffer holds a live query.
            unsafe { crate::query::q::query_d1(self.p()) }
        }
    }
}
impl Drop for QueryObj {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// `drv->m_base_table`
///
/// # Safety
///
/// `drv` points to the driver.
#[inline]
pub(crate) unsafe fn base_table(drv: *const u8) -> TableRef {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(drv, D_BASE_TABLE)
    }
}

/// `drv->m_base_table->where()` into `q` (uninitialized).
///
/// # Safety
///
/// `q` is storage for a `Query` and `drv` points to the driver.
pub(crate) unsafe fn where_(q: *mut u8, drv: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t = crate::table_ref::table_ref_arrow(drv.add(D_BASE_TABLE).cast());
        let own: crate::table_ref::TableRefRepr = rd(t, L::Table_m_own_ref);
        crate::query::q::query_c1_tv(q, own, core::ptr::null_mut());
    }
}

/// `Query(drv->m_base_table)` into `q` (uninitialized).
///
/// # Safety
///
/// `q` is storage for a `Query` and `drv` points to the driver.
pub(crate) unsafe fn query_of_base(q: *mut u8, drv: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t: crate::table_ref::TableRefRepr = rd(drv, D_BASE_TABLE);
        crate::query::q::query_c1_tv(q, t, core::ptr::null_mut());
    }
}

/// `drv->m_args`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`.
#[inline]
pub(crate) unsafe fn drv_args(drv: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(drv, D_ARGS)
    }
}

// --- exceptions --------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum QErr {
    Syntax,
    Query,
    Arg,
}

/// The destructors `__cxa_throw` is given.
///
/// # Safety
///
/// `p` points to a live exception of that type that is not used afterwards.
unsafe extern "C" fn syntax_error_d1(p: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { crate::exceptions::SyntaxError::d1(p) }
}
/// # Safety
///
/// As for [`syntax_error_d1`].
unsafe extern "C" fn invalid_query_error_d1(p: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { crate::exceptions::InvalidQueryError::d1(p) }
}
/// # Safety
///
/// As for [`syntax_error_d1`].
unsafe extern "C" fn invalid_query_arg_error_d1(p: *mut u8) {
    // SAFETY: the caller's contract.
    unsafe { crate::exceptions::InvalidQueryArgError::d1(p) }
}

/// Allocates the exception, builds it from the message, and throws it.
fn throw_built(kind: QErr, msg: &[u8]) -> ! {
    let pe = PendingException::new(L::Exception_SIZE);
    use crate::exceptions::{InvalidQueryArgError as A, InvalidQueryError as Q, SyntaxError as S};
    let (code, vt, ti, d1): (i32, *const u8, *const u8, unsafe extern "C" fn(*mut u8)) = match kind {
        QErr::Syntax => (CODE_SYNTAX, S::VTABLE.as_ptr().cast(), S::TI.as_ptr().cast(), syntax_error_d1),
        QErr::Query => (CODE_INVALID_QUERY, Q::VTABLE.as_ptr().cast(), Q::TI.as_ptr().cast(), invalid_query_error_d1),
        QErr::Arg => (CODE_INVALID_QUERY_ARG, A::VTABLE.as_ptr().cast(), A::TI.as_ptr().cast(), invalid_query_arg_error_d1),
    };
    // SAFETY: `pe` is fresh storage of an `Exception`'s size; it is built as
    // `InvalidArgument`, given the subclass vptr and thrown with the
    // subclass typeinfo and destructor.
    unsafe {
        crate::exceptions::invalid_argument_c1(pe.ptr(), code, msg.len(), msg.as_ptr());
        wr(pe.ptr(), 0, vt.add(16));
        pe.throw(ti, d1)
    }
}

/// `throw E("literal")`
pub(crate) fn throw_lit(kind: QErr, msg: &[u8]) -> ! {
    throw_built(kind, msg)
}

/// `throw E(util::format(fmt, values()...))`: the exception is allocated
/// first, then the arguments and the message are built.
///
/// # Safety
///
/// Every `Printable` that `values` returns refers to data that is live
/// until the message is built.
pub(crate) unsafe fn throw_fmt<'a, const N: usize>(
    kind: QErr,
    fmt: &core::ffi::CStr,
    values: impl FnOnce() -> [Printable<'a>; N],
) -> ! {
    // SAFETY: the caller's contract; the message string is guarded until the throw.
    unsafe {
        let pe = PendingException::new(L::Exception_SIZE);
        let vals = values();
        let mut msg = LocalString::new();
        format_into(msg.ptr(), fmt, &vals);
        let g = StringGuard(msg.ptr());
        let pe2 = pe;
        let code_msg = s_bytes(msg.ptr());
        // The constructor copies the message; the temporary is freed before the throw.
        throw_with_guard(pe2, kind, code_msg, g)
    }
}

/// # Safety
///
/// `msg` borrows the string `g` guards (or outlives it).
unsafe fn throw_with_guard(pe: PendingException, kind: QErr, msg: &[u8], g: StringGuard) -> ! {
    use crate::exceptions::{InvalidQueryArgError as A, InvalidQueryError as Q, SyntaxError as S};
    let (code, vt, ti, d1): (i32, *const u8, *const u8, unsafe extern "C" fn(*mut u8)) = match kind {
        QErr::Syntax => (CODE_SYNTAX, S::VTABLE.as_ptr().cast(), S::TI.as_ptr().cast(), syntax_error_d1),
        QErr::Query => (CODE_INVALID_QUERY, Q::VTABLE.as_ptr().cast(), Q::TI.as_ptr().cast(), invalid_query_error_d1),
        QErr::Arg => (CODE_INVALID_QUERY_ARG, A::VTABLE.as_ptr().cast(), A::TI.as_ptr().cast(), invalid_query_arg_error_d1),
    };
    // SAFETY: as in `throw_built`; the caller's contract keeps `msg` live
    // until the constructor has copied it, before `g` frees it.
    unsafe {
        crate::exceptions::invalid_argument_c1(pe.ptr(), code, msg.len(), msg.as_ptr());
        wr(pe.ptr(), 0, vt.add(16));
        drop(g);
        pe.throw(ti, d1)
    }
}

/// `Printable(std::string_view)` / `Printable(const char*)`
pub(crate) fn p_sv(s: &[u8]) -> Printable<'_> {
    p_bytes(s)
}
/// `Printable(const char*)` of a NUL-terminated string.
///
/// # Safety
///
/// `s` points to a NUL-terminated string that outlives the `Printable`.
pub(crate) unsafe fn p_cstr<'a>(s: *const u8) -> Printable<'a> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        p_bytes(core::ffi::CStr::from_ptr(s.cast()).to_bytes())
    }
}
/// # Safety
///
/// `s` points to a live `std::string` that outlives the `Printable`.
pub(crate) unsafe fn p_str<'a>(s: *const u8) -> Printable<'a> {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        p_string(s)
    }
}
pub(crate) fn p_u(v: u64) -> Printable<'static> {
    p_uint(v)
}

/// `get_data_type_name(type)`
pub(crate) fn type_name(t: i32) -> *const u8 {
    crate::table::get_data_type_name(t)
}

// --- string_for_op / check_escapes -------------------------------------------


pub(crate) fn op_str(op: u8) -> &'static [u8] {
    match op {
        0 => b"=",
        1 => b"!=",
        2 => b">",
        3 => b"<",
        4 => b">=",
        5 => b"<=",
        6 => b"beginswith",
        7 => b"endswith",
        8 => b"contains",
        9 => b"like",
        10 => b"in",
        11 => b"text",
        _ => b"",
    }
}

/// `std::string_view string_for_op(CompareType op)`
#[export_name = "_ZN5realm12query_parser13string_for_opENS0_11CompareTypeE"]
pub extern "C" fn string_for_op(op: u32) -> StringView {
    let s = op_str(op as u8);
    StringView { len: s.len(), data: s.as_ptr() }
}

/// `std::string check_escapes(const char* str)`
///
/// # Safety
///
/// `ret` is storage for the returned `std::string` and `s` points to a
/// NUL-terminated string.
#[export_name = "_ZN5realm12query_parser13check_escapesB5cxx11EPKc"]
pub unsafe extern "C-unwind" fn check_escapes(ret: *mut u8, mut s: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract; every `p` is inside `s`, before its NUL.
    unsafe {
        let mut out = LocalString::new();
        crate::serializer::s_init_empty(out.ptr());
        let og = StringGuard(out.ptr());
        let mut p = libc_strchr(s, b'\\');
        while !p.is_null() {
            // `ret += std::string(str, p)`
            {
                let mut tmp = LocalString::new();
                std_string_from_bytes(tmp.ptr(), core::slice::from_raw_parts(s, p as usize - s as usize));
                let tg = StringGuard(tmp.ptr());
                s_append(out.ptr(), s_bytes(tmp.ptr()));
                drop(tg);
            }
            p = p.add(1);
            match *p {
                b' ' => crate::serializer::string_push_back(out.ptr(), b' '),
                b't' => crate::serializer::string_push_back(out.ptr(), b'\t'),
                b'r' => crate::serializer::string_push_back(out.ptr(), b'\r'),
                b'n' => crate::serializer::string_push_back(out.ptr(), b'\n'),
                _ => {}
            }
            s = p.add(1);
            p = libc_strchr(s, b'\\');
        }
        // `ret + std::string(str)`: the temporary gets `ret` inserted at its front
        // and is moved into the result.
        let mut tmp = LocalString::new();
        std_string_from_bytes(tmp.ptr(), core::ffi::CStr::from_ptr(s.cast()).to_bytes());
        let tg = StringGuard(tmp.ptr());
        crate::serializer::s_prepend(tmp.ptr(), s_bytes(out.ptr()));
        crate::serializer::s_move_construct(ret, tmp.ptr());
        drop(tg);
        drop(og);
        ret
    }
}

/// # Safety
///
/// `s` points to a NUL-terminated string.
unsafe fn libc_strchr(s: *const u8, c: u8) -> *const u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        extern "C" {
            fn strchr(s: *const u8, c: i32) -> *const u8;
        }
        strchr(s, c as i32)
    }
}

// --- ParserDriver ------------------------------------------------------------

/// `ParserDriver::ParserDriver(TableRef t, Arguments& args, const KeyPathMapping& mapping)`
///
/// # Safety
///
/// `this` is storage for a `ParserDriver`; `t`/`ver` are a table ref,
/// `args` points to live `Arguments` and `mapping` to a live `KeyPathMapping`,
/// both outliving the driver.
#[export_name = "_ZN5realm12query_parser12ParserDriverC1ENS_8TableRefERNS0_9ArgumentsERKNS0_14KeyPathMappingE"]
pub unsafe extern "C-unwind" fn parser_driver_c1(this: *mut u8, t: *mut u8, ver: u64, args: *mut u8, mapping: *const u8) {
    // SAFETY: the caller's contract; the guard destroys the mapping copy if a later step unwinds.
    unsafe {
        core::ptr::write_bytes(this, 0, 0x40);
        wr(this, D_BASE_TABLE, t);
        wr(this, D_BASE_TABLE + 8, ver);
        wr(this, D_ARGS, args);
        crate::parser::keypath_mapping::kpm_copy(this.add(D_MAPPING), mapping);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds a constructed mapping that nothing else destroys.
                unsafe { crate::parser::keypath_mapping::kpm_destroy(self.0) }
            }
        }
        let g = G(this.add(D_MAPPING));
        core::ptr::write_bytes(this.add(D_PARSE_NODES), 0, 0x18);
        wr::<*mut u8>(this, D_SCANNER, core::ptr::null_mut());
        std_string_from_bytes(this.add(D_PARSE_BUFFER), b"");
        std_string_from_bytes(this.add(D_ERROR_STRING), b"");
        wr::<*mut u8>(this, D_SCAN_BUFFER, core::ptr::null_mut());
        wr::<u8>(this, D_PARSE_ERROR, 0);
        yylex_init(this.add(D_SCANNER).cast());
        core::mem::forget(g);
    }
}
/// # Safety
///
/// As for [`parser_driver_c1`].
#[export_name = "_ZN5realm12query_parser12ParserDriverC2ENS_8TableRefERNS0_9ArgumentsERKNS0_14KeyPathMappingE"]
pub unsafe extern "C-unwind" fn parser_driver_c2(this: *mut u8, t: *mut u8, ver: u64, args: *mut u8, mapping: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parser_driver_c1(this, t, ver, args, mapping)
    }
}

/// `ParserDriver::~ParserDriver()`
///
/// # Safety
///
/// `this` points to a live `ParserDriver` that is not used afterwards.
#[export_name = "_ZN5realm12query_parser12ParserDriverD1Ev"]
pub unsafe extern "C-unwind" fn parser_driver_d1(this: *mut u8) {
    // SAFETY: the caller's contract; the parse nodes are owned by the driver.
    unsafe {
        yylex_destroy(rd(this, D_SCANNER));
        std_string_dispose(this.add(D_ERROR_STRING));
        std_string_dispose(this.add(D_PARSE_BUFFER));
        let v = &mut *(this.add(D_PARSE_NODES) as *mut CxxVec<8>);
        let mut p = v.begin;
        while p != v.end {
            vdelete(rd(p, 0));
            p = p.add(8);
        }
        v.free_storage();
        crate::parser::keypath_mapping::kpm_destroy(this.add(D_MAPPING));
        nodes::string_vec_destroy(this.add(D_STATE + L::SerialisationState_subquery_prefix_list));
    }
}
/// # Safety
///
/// As for [`parser_driver_d1`].
#[export_name = "_ZN5realm12query_parser12ParserDriverD2Ev"]
pub unsafe extern "C-unwind" fn parser_driver_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parser_driver_d1(this)
    }
}

/// `int ParserDriver::parse(const std::string& str)`
///
/// # Safety
///
/// `this` points to a live `ParserDriver` and `s` to a live `std::string`.
#[export_name = "_ZN5realm12query_parser12ParserDriver5parseERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn parser_driver_parse(this: *mut u8, s: *const u8) -> i32 {
    // SAFETY: the caller's contract; the parser is destroyed on every path.
    unsafe {
        s_append(this.add(D_PARSE_BUFFER), s_bytes(s));
        s_append(this.add(D_PARSE_BUFFER), b"\0\0");
        scan_begin(this, rd(this, D_SCANNER), 0);
        struct P([u64; PARSER_SIZE / 8], bool);
        impl Drop for P {
            fn drop(&mut self) {
                if self.1 {
                    // SAFETY: armed once the parser is constructed in the buffer.
                    unsafe { parser_d1(self.0.as_mut_ptr().cast()) }
                }
            }
        }
        let mut p = P([0; PARSER_SIZE / 8], false);
        let pp: *mut u8 = p.0.as_mut_ptr().cast();
        parser_c1(pp, this, rd(this, D_SCANNER));
        p.1 = true;
        parser_set_debug_level(pp, 0);
        let res = parser_call(pp);
        if rd::<u8>(this, D_PARSE_ERROR) != 0 {
            let es = this.add(D_ERROR_STRING);
            throw_fmt(QErr::Syntax, c"Invalid predicate: '%1': %2", || [p_str(s), p_str(es)]);
        }
        p.1 = false;
        parser_d1(pp);
        res
    }
}

// --- Table::query ------------------------------------------------------------

/// `Query Table::query(const std::string&, Arguments&, const KeyPathMapping&) const`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `table` points to a live
/// `Table`, `s` to a live `std::string`, `args` to live `Arguments` and
/// `mapping` to a live `KeyPathMapping`.
#[export_name = "_ZNK5realm5Table5queryERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERNS_12query_parser9ArgumentsERKNS9_14KeyPathMappingE"]
pub unsafe extern "C-unwind" fn table_query_args(
    ret: *mut u8,
    table: *const u8,
    s: *const u8,
    args: *mut u8,
    mapping: *const u8,
) -> *mut u8 {
    // SAFETY: the caller's contract; the bind, ordering, query and driver guards drop in
    // that order (the reverse of construction), as the C++ locals do.
    unsafe {
        struct Drv([u64; D_SIZE / 8], bool);
        impl Drop for Drv {
            fn drop(&mut self) {
                if self.1 {
                    // SAFETY: armed once the driver is constructed in the buffer.
                    unsafe { parser_driver_d1(self.0.as_mut_ptr().cast()) }
                }
            }
        }
        let mut drv = Drv([0; D_SIZE / 8], false);
        let d: *mut u8 = drv.0.as_mut_ptr().cast();
        parser_driver_c1(d, rd(table, L::Table_m_own_ref), rd(table, L::Table_m_own_ref + 8), args, mapping);
        drv.1 = true;
        parser_driver_parse(d, s);
        let result: *mut u8 = rd(d, D_RESULT);
        vf::<unsafe extern "C-unwind" fn(*mut u8)>(result, VS_CANONICALIZE)(result);
        let result: *mut u8 = rd(d, D_RESULT);
        let mut q = QueryObj::new();
        vf::<unsafe extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8>(result, VS_QUERY_VISIT)(q.p(), result, d);
        q.arm();
        let mut ord = OrderingUPtr(core::ptr::null_mut());
        ordering::descriptor_ordering_node_visit(&raw mut ord.0, rd(d, D_ORDERING), d);
        // `bind_ptr<DescriptorOrdering>(unique_ptr&&)`
        let mut bind = Bind(core::ptr::null_mut());
        let o = core::mem::replace(&mut ord.0, core::ptr::null_mut());
        if !o.is_null() {
            crate::query::q::ordering_bind(o);
        }
        bind.0 = o;
        let qr = crate::query::q::query_set_ordering(q.p(), &raw mut bind.0);
        crate::query::q::query_copy_c1(ret, qr);
        // `bind`, `ord`, `q` and `drv` are destroyed in that order, in place.
        ret
    }
}

/// `std::unique_ptr<DescriptorOrdering>`
struct OrderingUPtr(*mut u8);
impl Drop for OrderingUPtr {
    fn drop(&mut self) {
        // SAFETY: null, or the ordering `visit` returned, owned here.
        unsafe { vdelete(self.0) }
    }
}
/// `util::bind_ptr<DescriptorOrdering>`
struct Bind(*mut u8);
impl Drop for Bind {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a non-null pointer is an ordering this guard bound.
            unsafe { crate::query::q::ordering_unbind(self.0) }
        }
    }
}

/// `Query Table::query(const std::string&, const std::vector<MixedArguments::Arg>&) const`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `table` points to a live
/// `Table`, `s` to a live `std::string` and `arguments` to a live
/// `std::vector<MixedArguments::Arg>`.
#[export_name = "_ZNK5realm5Table5queryERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorIN5mpark7variantIJNS_5MixedES9_ISC_SaISC_EEEEESaISF_EE"]
pub unsafe extern "C-unwind" fn table_query_vec(ret: *mut u8, table: *const u8, s: *const u8, arguments: *const CxxVec<32>) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut args = MixedArgumentsObj::new();
        args.construct(arguments);
        let mut mapping = [0u64; crate::parser::keypath_mapping::KPM_SIZE / 8];
        let mp: *mut u8 = mapping.as_mut_ptr().cast();
        crate::parser::keypath_mapping::kpm_init(mp);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds a constructed mapping that nothing else destroys.
                unsafe { crate::parser::keypath_mapping::kpm_destroy(self.0) }
            }
        }
        let g = G(mp);
        table_query_args(ret, table, s, args.p(), mp);
        drop(g);
        args.destroy();
        ret
    }
}

/// `Query Table::query(const std::string&, const std::vector<MixedArguments::Arg>&, const KeyPathMapping&) const`
///
/// # Safety
///
/// As for [`table_query_vec`], and `mapping` points to a live `KeyPathMapping`.
#[export_name = "_ZNK5realm5Table5queryERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorIN5mpark7variantIJNS_5MixedES9_ISC_SaISC_EEEEESaISF_EERKNS_12query_parser14KeyPathMappingE"]
pub unsafe extern "C-unwind" fn table_query_vec_mapping(
    ret: *mut u8,
    table: *const u8,
    s: *const u8,
    arguments: *const CxxVec<32>,
    mapping: *const u8,
) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut args = MixedArgumentsObj::new();
        args.construct(arguments);
        table_query_args(ret, table, s, args.p(), mapping);
        args.destroy();
        ret
    }
}

/// `Query Table::query(const std::string&, const std::vector<Mixed>&, const KeyPathMapping&) const`
///
/// # Safety
///
/// As for [`table_query_mixed`], and `mapping` points to a live `KeyPathMapping`.
#[export_name = "_ZNK5realm5Table5queryERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorINS_5MixedESaISA_EERKNS_12query_parser14KeyPathMappingE"]
pub unsafe extern "C-unwind" fn table_query_mixed_mapping(
    ret: *mut u8,
    table: *const u8,
    s: *const u8,
    arguments: *const CxxVec<24>,
    mapping: *const u8,
) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut args = MixedArgumentsObj::new();
        args.construct_from_mixed(arguments);
        table_query_args(ret, table, s, args.p(), mapping);
        args.destroy();
        ret
    }
}

/// `Query Table::query(const std::string&, const std::vector<Mixed>&) const`
///
/// # Safety
///
/// `ret` is storage for the returned `Query`, `table` points to a live
/// `Table`, `s` to a live `std::string` and `arguments` to a live
/// `std::vector<Mixed>`.
#[export_name = "_ZNK5realm5Table5queryERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKSt6vectorINS_5MixedESaISA_EE"]
pub unsafe extern "C-unwind" fn table_query_mixed(ret: *mut u8, table: *const u8, s: *const u8, arguments: *const CxxVec<24>) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut args = MixedArgumentsObj::new();
        args.construct_from_mixed(arguments);
        let mut mapping = [0u64; crate::parser::keypath_mapping::KPM_SIZE / 8];
        let mp: *mut u8 = mapping.as_mut_ptr().cast();
        crate::parser::keypath_mapping::kpm_init(mp);
        struct G(*mut u8);
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard holds a constructed mapping that nothing else destroys.
                unsafe { crate::parser::keypath_mapping::kpm_destroy(self.0) }
            }
        }
        let g = G(mp);
        table_query_args(ret, table, s, args.p(), mp);
        drop(g);
        args.destroy();
        ret
    }
}

/// `ParserDriver::s_default_args` (`NoArguments`) and
/// `ParserDriver::s_default_mapping` (`KeyPathMapping`).
#[export_name = "_ZN5realm12query_parser12ParserDriver14s_default_argsE"]
static mut S_DEFAULT_ARGS: [u64; 2] = [0; 2];
#[export_name = "_ZN5realm12query_parser12ParserDriver17s_default_mappingE"]
static mut S_DEFAULT_MAPPING: [u64; crate::parser::keypath_mapping::KPM_SIZE / 8] = [0; crate::parser::keypath_mapping::KPM_SIZE / 8];
const _: () = assert!(crate::parser::keypath_mapping::KPM_SIZE == 0x70);
extern "C" {
    #[link_name = "_ZTVN5realm12query_parser11NoArgumentsE"]
    static VT_NO_ARGUMENTS: [*const u8; 0];
    fn __cxa_atexit(f: unsafe extern "C" fn(*mut u8), obj: *mut u8, dso: *mut u8) -> i32;
    static __dso_handle: u8;
}

/// `_GLOBAL__sub_I_driver.cpp`: constructs both statics and registers their
/// destructors. In the oracle it runs right after realm_coordinator.cpp's
/// initializer, which calls it (see `coordinator.rs`).
///
/// # Safety
///
/// Called once, by the static initializer, before any parse.
pub(crate) unsafe fn init_statics() {
    // SAFETY: the statics are written once, before anyone reads them.
    unsafe {
        let args = (&raw mut S_DEFAULT_ARGS).cast::<u8>();
        // NoArguments(): Arguments(0)
        wr::<usize>(args, 8, 0);
        wr::<*const u8>(args, 0, (&raw const VT_NO_ARGUMENTS).cast::<u8>().add(16));
        __cxa_atexit(linkage::na_d1, args, (&raw const __dso_handle).cast_mut());
        let mapping = (&raw mut S_DEFAULT_MAPPING).cast::<u8>();
        crate::parser::keypath_mapping::kpm_init(mapping);
        __cxa_atexit(linkage::kpm_d1, mapping, (&raw const __dso_handle).cast_mut());
    }
}
/// `&ParserDriver::s_default_args`
pub(crate) fn default_args() -> *mut u8 {
    (&raw mut S_DEFAULT_ARGS).cast()
}
/// `&ParserDriver::s_default_mapping`
pub(crate) fn default_mapping() -> *const u8 {
    (&raw const S_DEFAULT_MAPPING).cast()
}

/// `void query_parser::parse(const std::string& str)`: a default driver.
///
/// # Safety
///
/// `s` points to a live `std::string`; `init_statics` has run.
#[export_name = "_ZN5realm12query_parser5parseERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn query_parser_parse(s: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        struct Drv([u64; D_SIZE / 8], bool);
        impl Drop for Drv {
            fn drop(&mut self) {
                if self.1 {
                    // SAFETY: armed once the driver is constructed in the buffer.
                    unsafe { parser_driver_d1(self.0.as_mut_ptr().cast()) }
                }
            }
        }
        let mut drv = Drv([0; D_SIZE / 8], false);
        let d: *mut u8 = drv.0.as_mut_ptr().cast();
        parser_driver_c1(d, core::ptr::null_mut(), 0, default_args(), default_mapping());
        drv.1 = true;
        parser_driver_parse(d, s);
    }
}

/// `typeid(*p).name()` pointer: the name as `std::type_info::operator==` compares it.
///
/// # Safety
///
/// `p` is null or points to a live polymorphic object.
pub(crate) unsafe fn type_name_of(p: *const u8) -> *const u8 {
    // SAFETY: the caller's contract; the typeinfo sits before the vtable's first slot.
    unsafe {
        if p.is_null() {
            __cxa_bad_typeid();
        }
        let vt: *const u8 = rd(p, 0);
        let ti: *const u8 = rd(vt.sub(8), 0);
        rd(ti, 8)
    }
}
/// `std::type_info::operator==` on the names.
///
/// # Safety
///
/// `a` and `b` point to NUL-terminated type names.
pub(crate) unsafe fn type_names_eq(a: *const u8, b: *const u8) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if a == b {
            return true;
        }
        if *a == b'*' {
            return false;
        }
        extern "C" {
            fn strcmp(a: *const u8, b: *const u8) -> i32;
        }
        let b = if *b == b'*' { b.add(1) } else { b };
        strcmp(a, b) == 0
    }
}
/// `dynamic_cast<To*>(p)` from `From*` (public single inheritance).
///
/// # Safety
///
/// As for [`dyn_cast_hint`].
pub(crate) unsafe fn dyn_cast(p: *const u8, from_ti: *const u8, to_ti: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        dyn_cast_hint(p, from_ti, to_ti, 0)
    }
}
/// `dynamic_cast<To*>(p)` with GCC's `src2dst` hint (-2: `From` is not a
/// public base of `To`, as for a cross cast).
///
/// # Safety
///
/// `p` is null or points to a live object whose static type is `from_ti`;
/// both are `std::type_info`s of polymorphic classes.
pub(crate) unsafe fn dyn_cast_hint(p: *const u8, from_ti: *const u8, to_ti: *const u8, hint: isize) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if p.is_null() {
            return core::ptr::null_mut();
        }
        __dynamic_cast(p, from_ti, to_ti, hint)
    }
}

/// `size_t(strtol(s.substr(from).c_str(), nullptr, 10))`
///
/// # Safety
///
/// `s` points to a live `std::string`.
pub(crate) unsafe fn arg_number(s: *const u8, from: usize) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = s_bytes(s);
        let mut tmp = LocalString::new();
        // The callers assert the prefix is there, so `substr` cannot throw.
        std_string_from_bytes(tmp.ptr(), &b[from.min(b.len())..]);
        let g = StringGuard(tmp.ptr());
        let n = strtol(s_ptr(tmp.ptr()), core::ptr::null_mut(), 10) as usize;
        drop(g);
        n
    }
}

