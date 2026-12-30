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
use crate::throw::{Class, format, throw, throw_foreign};
use crate::abi::layout as L;
use crate::array_mixed::Mixed;
use crate::cxx::operator_delete;
use crate::db::{format_into, p_bytes, p_string, p_uint, Printable};
use crate::parser::keypath_mapping::KeyPathMapping;
use crate::query::q::{qp, Query};
use crate::query::query_box::SharedOrdering;
use crate::query_engine::{rd, wr, CxxVec, LocalString, StringGuard, TableRef};
use crate::table::Table;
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
pub(crate) const D_PARSE_NODES: usize = D_MAPPING + size_of::<KeyPathMapping>();
pub(crate) const D_SCANNER: usize = D_PARSE_NODES + 0x18;
pub(crate) const D_PARSE_BUFFER: usize = D_SCANNER + 8;
pub(crate) const D_ERROR_STRING: usize = D_PARSE_BUFFER + 0x20;
pub(crate) const D_SCAN_BUFFER: usize = D_ERROR_STRING + 0x20;
pub(crate) const D_PARSE_ERROR: usize = D_SCAN_BUFFER + 8;
pub(crate) const D_SIZE: usize = D_PARSE_ERROR + 8;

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
        let own: crate::table_ref::TableRefRepr = crate::table::Table::from_ptr(t).own_ref();
        qp(q).write(Query::of_table(own));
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
        qp(q).write(Query::of_table(t));
    }
}

/// `drv->m_args`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`.
#[inline]
pub(crate) unsafe fn drv_args<'a>(drv: *const u8) -> &'a Arguments<'a> {
    // SAFETY: the caller's contract. The arguments live longer than the driver.
    unsafe { &*rd::<*const Arguments>(drv, D_ARGS) }
}

/// `drv->m_mapping`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`. Nothing else uses the mapping during `'a`.
#[inline]
pub(crate) unsafe fn drv_mapping<'a>(drv: *mut u8) -> &'a mut KeyPathMapping {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe { &mut *drv.add(D_MAPPING).cast() }
}

// --- exceptions --------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum QErr {
    Syntax,
    Query,
    Arg,
}

/// `throw E("literal")`
pub(crate) fn throw_lit(kind: QErr, msg: &[u8]) -> ! {
    match kind {
        QErr::Syntax => throw(Class::SyntaxError, CODE_SYNTAX, msg),
        QErr::Query => throw(Class::InvalidQueryError, CODE_INVALID_QUERY, msg),
        QErr::Arg => throw(Class::InvalidQueryArgError, CODE_INVALID_QUERY_ARG, msg),
    }
}

/// `throw E(util::format(fmt, values()...))`
pub(crate) fn throw_fmt<'a, const N: usize>(
    kind: QErr,
    fmt: &core::ffi::CStr,
    values: impl FnOnce() -> [Printable<'a>; N],
) -> ! {
    throw_lit(kind, &format(fmt, &values()))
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
/// `this` is storage for a `ParserDriver`. `args` lives longer than the driver, and so does the table.
pub(crate) unsafe fn parser_driver_c1(this: *mut u8, table: TableRef, args: &Arguments, mapping: KeyPathMapping) {
    // SAFETY: the caller's contract.
    unsafe {
        core::ptr::write_bytes(this, 0, D_SIZE);
        wr(this, D_BASE_TABLE, table);
        wr::<*const Arguments>(this, D_ARGS, args);
        this.add(D_MAPPING).cast::<KeyPathMapping>().write(mapping);
        std_string_from_bytes(this.add(D_PARSE_BUFFER), b"");
        std_string_from_bytes(this.add(D_ERROR_STRING), b"");
        yylex_init(this.add(D_SCANNER).cast());
    }
}

/// `ParserDriver::~ParserDriver()`
///
/// # Safety
///
/// `this` points to a live `ParserDriver` that is not used afterwards.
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
        this.add(D_MAPPING).cast::<KeyPathMapping>().drop_in_place();
        nodes::string_vec_destroy(this.add(D_STATE + L::SerialisationState_subquery_prefix_list));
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

/// `Table::query(text, args, mapping)`
pub(crate) fn table_query(table: &Table, text: &[u8], args: &Arguments, mapping: KeyPathMapping) -> Query {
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
    // SAFETY: the driver stays in its buffer until the guard destroys it, after the query and what it was made of.
    unsafe {
        parser_driver_c1(d, table.own_ref(), args, mapping);
        drv.1 = true;
        crate::cxx::with_string(text, |text| parser_driver_parse(d, (&raw const *text).cast())); // Throws
        let result: *mut u8 = rd(d, D_RESULT);
        vf::<unsafe extern "C-unwind" fn(*mut u8)>(result, VS_CANONICALIZE)(result);
        let result: *mut u8 = rd(d, D_RESULT);
        let mut q = QueryObj::new();
        vf::<unsafe extern "C-unwind" fn(*mut u8, *mut u8, *mut u8) -> *mut u8>(result, VS_QUERY_VISIT)(q.p(), result, d);
        q.arm();
        let ordering = ordering::descriptor_ordering_node_visit(rd(d, D_ORDERING), d); // Throws
        (*qp(q.p())).ordering = ordering.map(SharedOrdering::new);
        // C++ copies the query here, and the number of copies can be seen in the order of what a query finds.
        (*qp(q.p())).clone() // Throws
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
            throw_foreign(Class::StdException, b"std::bad_typeid");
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
