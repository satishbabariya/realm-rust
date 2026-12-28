//! `parser/generated/query_bison.cpp`: the bison (lalr1.cc, variant values,
//! parse.trace, parse.error verbose) parser of the query language.
//!
//! The tables come from the oracle's generated file through
//! `migration/tools/gen_bison_tables.py` (`bison_tables.rs`). Everything else
//! mirrors the skeleton and the grammar actions as GCC 13 compiled them:
//!
//! - the parser object (`yy::parser`, 0x40 bytes): vptr, `yydebug_` at 8,
//!   `yycdebug_` at 0x10, the stack (`std::vector<stack_symbol_type>`) at
//!   0x18, `drv` at 0x30, `scanner` at 0x38. The constructor builds the stack
//!   vector with 200 empty symbols (12800 bytes);
//! - a stack symbol (0x40, align 16): the state byte at 0, the variant value
//!   at 0x10 (a 32-byte buffer) and its `yytypeid_` at 0x30. A lookahead
//!   (`symbol_type`) has its kind (`int`) at 0 and the same value layout;
//! - each action builds its nodes through
//!   `ParserDriver::ParserNodeStore::create<T>(...)`: `operator new`, the
//!   node's (inline) constructor, then `m_store.push_back(unique_ptr)`.
//!
//! The node classes keep their vtables in driver.o, except `PathNode` and
//! `PostOpNode` (no key function), whose vtables, typeinfo and destructors
//! are emitted here as query_bison.o emits them.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

#![allow(clippy::missing_safety_doc)]

use crate::types::StringView;
use super::bison_tables::*;
use super::keypath_mapping::StrGuard;
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::serializer::{s_append, s_assign, s_bytes, s_copy_assign, s_move_construct, s_ptr, string_reserve};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ffi::c_char;
use core::ptr::null_mut;
use crate::parser::query_flex::kp_yylex as yylex;
use crate::parser::driver::args::{get_arg_for_coordinate, get_arg_for_index};
use crate::parser::driver::geo::{
    geospatial_node_add_loop_to_polygon as add_loop_to_polygon,
    geospatial_node_add_point_to_loop as add_point_to_loop,
    geospatial_node_c1_box as geospatial_node_box,
    geospatial_node_c1_circle as geospatial_node_circle,
    geospatial_node_c1_loop as geospatial_node_loop,
};
use crate::parser::driver::nodes::parser_node_d2;
use crate::parser::driver::string_for_op;

// --- layouts -----------------------------------------------------------------

const P_DEBUG: usize = 0x8;
const P_CDEBUG: usize = 0x10;
const P_STACK: usize = 0x18;
const P_DRV: usize = 0x30;
const P_SCANNER: usize = 0x38;
const PARSER_SIZE: usize = 0x40;

/// `stack_symbol_type` / `symbol_type`
const SS: usize = 0x40;
const SS_STATE: usize = 0;
const SYM_KIND: usize = 0;
const VAL: usize = 0x10;
const VAL_TYPEID: usize = 0x30;
const STACK_INIT: usize = 200;

const SYM_YYEMPTY: i32 = -2;
const SYM_YYEOF: i32 = 0;
const SYM_YYERROR: i32 = 1;
const SYM_YYUNDEF: i32 = 2;

/// `ParserDriver`
const DRV_RESULT: usize = 0x30;
const DRV_ORDERING: usize = 0x38;
const DRV_STORE: usize = 0xc8;
const DRV_ERROR_STRING: usize = 0x108;
const DRV_PARSE_ERROR: usize = 0x130;

const STR: usize = L::StdString_SIZE;
const PE_SIZE: usize = L::PathElement_SIZE;
const PE_TYPE: usize = L::PathElement_m_type;
const PE_KEY: i32 = L::PathElement_Type_key;
const PE_INDEX: i32 = L::PathElement_Type_index;
const PE_ALL: i32 = L::PathElement_Type_all;

const _: () = assert!(STR == 0x20 && PE_SIZE == 0x28 && PE_TYPE == 0x20);

// Node layouts (see the probe in JOURNAL unit 133).
const CONSTANT_NODE_SIZE: usize = 0x80;
const LIST_NODE_SIZE: usize = 0x28;
const PATH_NODE_SIZE: usize = 0x70;
const PROPERTY_NODE_SIZE: usize = 0x80;
const SUBQUERY_NODE_SIZE: usize = 0x38;
const OPERATION_NODE_SIZE: usize = 0x20;
const COMPARE_NODE_SIZE: usize = 0x28;
const BETWEEN_NODE_SIZE: usize = 0x18;
const GEO_WITHIN_NODE_SIZE: usize = 0x38;
const GEOSPATIAL_NODE_SIZE: usize = 0x60;
const POST_OP_NODE_SIZE: usize = 0x30;
const DESCRIPTOR_NODE_SIZE: usize = 0x58;
const DESCRIPTOR_ORDERING_NODE_SIZE: usize = 0x20;
const TRUE_OR_FALSE_NODE_SIZE: usize = 0x10;
const LOGICAL_NODE_SIZE: usize = 0x20;
const NOT_NODE_SIZE: usize = 0x10;
const LINK_AGGR_NODE_SIZE: usize = 0x38;
const LIST_AGGR_NODE_SIZE: usize = 0x18;
const SYNTAX_ERROR_SIZE: usize = 0x10;

// PathNode
const PN_ELEMS: usize = 0x8;
const PN_CURRENT: usize = 0x20;
const PN_ARG: usize = 0x28;
const PN_BACKLINK_STR: usize = 0x48;
const PN_BACKLINK: usize = 0x68;

// ConstantNode::Type
const CT_NUMBER: i32 = 0;
const CT_INFINITY: i32 = 1;
const CT_NAN: i32 = 2;
const CT_FLOAT: i32 = 3;
const CT_STRING: i32 = 4;
const CT_STRING_BASE64: i32 = 5;
const CT_BINARY_STR: i32 = 6;
const CT_BINARY_BASE64: i32 = 7;
const CT_TIMESTAMP: i32 = 8;
const CT_UUID: i32 = 9;
const CT_OID: i32 = 10;
const CT_LINK: i32 = 11;
const CT_TYPED_LINK: i32 = 12;
const CT_NULL: i32 = 13;
const CT_TRUE: i32 = 14;
const CT_FALSE: i32 = 15;
const CT_ARG: i32 = 16;

// CompareType
const CMP_EQUAL: u8 = 0;
const CMP_NOT_EQUAL: u8 = 1;
const CMP_GREATER: u8 = 2;
const CMP_LESS: u8 = 3;
const CMP_GREATER_EQUAL: u8 = 4;
const CMP_LESS_EQUAL: u8 = 5;
const CMP_BEGINSWITH: u8 = 6;
const CMP_ENDSWITH: u8 = 7;
const CMP_CONTAINS: u8 = 8;
const CMP_LIKE: u8 = 9;
const CMP_IN: u8 = 10;
const CMP_TEXT: u8 = 11;

/// # Safety
///
/// `p` points to storage of the kind the name gives.
#[inline]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (p.add(off) as *const T).read_unaligned()
    }
}
/// # Safety
///
/// `p` points to storage of the kind the name gives.
#[inline]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (p.add(off) as *mut T).write_unaligned(v)
    }
}

// --- RTTI, vtables -----------------------------------------------------------

// syntax_error, parser, PathNode and PostOpNode: typeinfo and vtables as
// query_bison.o emits them (weak comdat data).
core::arch::global_asm!(
    r#"
    .section .rodata._ZTSN2yy6parser12syntax_errorE,"aG",@progbits,_ZTSN2yy6parser12syntax_errorE,comdat
    .weak _ZTSN2yy6parser12syntax_errorE
_ZTSN2yy6parser12syntax_errorE:
    .asciz "N2yy6parser12syntax_errorE"
    .section .data.rel.ro._ZTIN2yy6parser12syntax_errorE,"awG",@progbits,_ZTIN2yy6parser12syntax_errorE,comdat
    .weak _ZTIN2yy6parser12syntax_errorE
    .p2align 3
_ZTIN2yy6parser12syntax_errorE:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad _ZTSN2yy6parser12syntax_errorE
    .quad _ZTISt13runtime_error
    .section .data.rel.ro._ZTVN2yy6parser12syntax_errorE,"awG",@progbits,_ZTVN2yy6parser12syntax_errorE,comdat
    .weak _ZTVN2yy6parser12syntax_errorE
    .p2align 3
_ZTVN2yy6parser12syntax_errorE:
    .quad 0
    .quad _ZTIN2yy6parser12syntax_errorE
    .quad _ZN2yy6parser12syntax_errorD1Ev
    .quad _ZN2yy6parser12syntax_errorD0Ev
    .quad _ZNKSt13runtime_error4whatEv

    .section .rodata._ZTSN2yy6parserE,"aG",@progbits,_ZTSN2yy6parserE,comdat
    .weak _ZTSN2yy6parserE
_ZTSN2yy6parserE:
    .asciz "N2yy6parserE"
    .section .data.rel.ro._ZTIN2yy6parserE,"awG",@progbits,_ZTIN2yy6parserE,comdat
    .weak _ZTIN2yy6parserE
    .p2align 3
_ZTIN2yy6parserE:
    .quad _ZTVN10__cxxabiv117__class_type_infoE+16
    .quad _ZTSN2yy6parserE
    .section .data.rel.ro.local._ZTVN2yy6parserE,"awG",@progbits,_ZTVN2yy6parserE,comdat
    .weak _ZTVN2yy6parserE
    .p2align 3
_ZTVN2yy6parserE:
    .quad 0
    .quad _ZTIN2yy6parserE
    .quad _ZN2yy6parserD1Ev
    .quad _ZN2yy6parserD0Ev
    .quad _ZN2yy6parser5parseEv
    .quad _ZN2yy6parser5errorERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE
    .quad _ZNK2yy6parser15yysyntax_error_B5cxx11ERKNS0_7contextE
    .quad _ZNK2yy6parser16yy_reduce_print_Ei
    .quad _ZNK2yy6parser15yy_stack_print_Ev

    .section .rodata._ZTSN5realm12query_parser8PathNodeE,"aG",@progbits,_ZTSN5realm12query_parser8PathNodeE,comdat
    .weak _ZTSN5realm12query_parser8PathNodeE
_ZTSN5realm12query_parser8PathNodeE:
    .asciz "N5realm12query_parser8PathNodeE"
    .section .data.rel.ro._ZTIN5realm12query_parser8PathNodeE,"awG",@progbits,_ZTIN5realm12query_parser8PathNodeE,comdat
    .weak _ZTIN5realm12query_parser8PathNodeE
    .p2align 3
_ZTIN5realm12query_parser8PathNodeE:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad _ZTSN5realm12query_parser8PathNodeE
    .quad _ZTIN5realm12query_parser10ParserNodeE
    .section .data.rel.ro.local._ZTVN5realm12query_parser8PathNodeE,"awG",@progbits,_ZTVN5realm12query_parser8PathNodeE,comdat
    .weak _ZTVN5realm12query_parser8PathNodeE
    .p2align 3
_ZTVN5realm12query_parser8PathNodeE:
    .quad 0
    .quad _ZTIN5realm12query_parser8PathNodeE
    .quad _ZN5realm12query_parser8PathNodeD1Ev
    .quad _ZN5realm12query_parser8PathNodeD0Ev

    .section .rodata._ZTSN5realm12query_parser10PostOpNodeE,"aG",@progbits,_ZTSN5realm12query_parser10PostOpNodeE,comdat
    .weak _ZTSN5realm12query_parser10PostOpNodeE
_ZTSN5realm12query_parser10PostOpNodeE:
    .asciz "N5realm12query_parser10PostOpNodeE"
    .section .data.rel.ro._ZTIN5realm12query_parser10PostOpNodeE,"awG",@progbits,_ZTIN5realm12query_parser10PostOpNodeE,comdat
    .weak _ZTIN5realm12query_parser10PostOpNodeE
    .p2align 3
_ZTIN5realm12query_parser10PostOpNodeE:
    .quad _ZTVN10__cxxabiv120__si_class_type_infoE+16
    .quad _ZTSN5realm12query_parser10PostOpNodeE
    .quad _ZTIN5realm12query_parser10ParserNodeE
    .section .data.rel.ro.local._ZTVN5realm12query_parser10PostOpNodeE,"awG",@progbits,_ZTVN5realm12query_parser10PostOpNodeE,comdat
    .weak _ZTVN5realm12query_parser10PostOpNodeE
    .p2align 3
_ZTVN5realm12query_parser10PostOpNodeE:
    .quad 0
    .quad _ZTIN5realm12query_parser10PostOpNodeE
    .quad _ZN5realm12query_parser10PostOpNodeD1Ev
    .quad _ZN5realm12query_parser10PostOpNodeD0Ev
    .text
"#,
    options(att_syntax)
);

extern "C" {
    #[link_name = "_ZTVN2yy6parser12syntax_errorE"]
    static SYNTAX_ERROR_TV: u8;
    #[link_name = "_ZTIN2yy6parser12syntax_errorE"]
    static SYNTAX_ERROR_TI: u8;
    #[link_name = "_ZTVN2yy6parserE"]
    static PARSER_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser8PathNodeE"]
    static PATH_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser10PostOpNodeE"]
    static POST_OP_NODE_TV: u8;
    #[link_name = "_ZTINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    static STRING_TI: u8;
    #[link_name = "_ZSt4cerr"]
    static CERR: u8;

    // driver.o: vtables of the node classes with an out-of-line key function
    #[link_name = "_ZTVN5realm12query_parser6OrNodeE"]
    static OR_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser7AndNodeE"]
    static AND_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser7NotNodeE"]
    static NOT_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser12EqualityNodeE"]
    static EQUALITY_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser14RelationalNodeE"]
    static RELATIONAL_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser13StringOpsNodeE"]
    static STRING_OPS_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser11BetweenNodeE"]
    static BETWEEN_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser13GeoWithinNodeE"]
    static GEO_WITHIN_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser13OperationNodeE"]
    static OPERATION_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser12PropertyNodeE"]
    static PROPERTY_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser12LinkAggrNodeE"]
    static LINK_AGGR_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser12ListAggrNodeE"]
    static LIST_AGGR_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser12SubqueryNodeE"]
    static SUBQUERY_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser12ConstantNodeE"]
    static CONSTANT_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser8ListNodeE"]
    static LIST_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser14DescriptorNodeE"]
    static DESCRIPTOR_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser22DescriptorOrderingNodeE"]
    static DESCRIPTOR_ORDERING_NODE_TV: u8;
    #[link_name = "_ZTVN5realm12query_parser15TrueOrFalseNodeE"]
    static TRUE_OR_FALSE_NODE_TV: u8;

    fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    #[link_name = "__isoc23_strtoll"]
    fn strtoll(s: *const c_char, end: *mut *mut c_char, base: i32) -> i64;
    #[link_name = "__isoc23_strtol"]
    fn strtol(s: *const u8, end: *mut *const u8, base: i32) -> i64;
}

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn runtime_error_c2_string(this: *mut u8, what: *const u8);
    #[link_name = "_ZNSt13runtime_errorD2Ev"]
    fn runtime_error_d2(this: *mut u8);
    #[link_name = "_ZSt16__ostream_insertIcSt11char_traitsIcEERSt13basic_ostreamIT_T0_ES6_PKS3_l"]
    fn ostream_insert(os: *mut u8, s: *const u8, n: isize) -> *mut u8;
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_PKc"]
    fn ostream_cstr(os: *mut u8, s: *const c_char) -> *mut u8;
    #[link_name = "_ZStlsISt11char_traitsIcEERSt13basic_ostreamIcT_ES5_c"]
    fn ostream_char(os: *mut u8, c: u32) -> *mut u8;
    #[link_name = "_ZNSolsEi"]
    fn ostream_int(os: *mut u8, v: i32) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertIdEERSoT_"]
    fn ostream_double(os: *mut u8, v: f64) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertIbEERSoT_"]
    fn ostream_bool(os: *mut u8, v: u32) -> *mut u8;
    #[link_name = "_ZNSo9_M_insertIPKvEERSoT_"]
    fn ostream_ptr(os: *mut u8, v: *const u8) -> *mut u8;
}

const _: () = assert!(core::mem::size_of::<StringView>() == 16);

/// Distinct addresses standing in for the `typeid(T)` of the non-string
/// variant types. `yytypeid_` is only compared under `YY_ASSERT`, which this
/// build compiles out, so only "null or not" matters.
static VT_TYPEIDS: [u64; 8] = [0; 8];

fn vt_typeid(vt: u8) -> *const u8 {
    if vt == VT_STRING {
        core::ptr::addr_of!(STRING_TI)
    } else {
        core::ptr::addr_of!(VT_TYPEIDS[vt as usize]) as *const u8
    }
}

/// Bytes a `value.move<T>` copies for the trivially copyable types.
fn vt_size(vt: u8) -> usize {
    match vt {
        VT_PTR | VT_DOUBLE => 8,
        VT_COMPARE_TYPE | VT_BOOL => 1,
        VT_INT => 4,
        VT_OPT_GEOPOINT => 0x20,
        _ => 0,
    }
}

fn kind_vt(kind: i32) -> u8 {
    if kind < 0 {
        VT_NONE
    } else {
        KIND_VT[kind as usize]
    }
}

// --- the variant -------------------------------------------------------------

/// `value.emplace<T>()` (a value-initialized `T`).
///
/// # Safety
///
/// `v` points to an empty variant value slot.
unsafe fn val_emplace(v: *mut u8, vt: u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if vt == VT_NONE {
            return;
        }
        wr(v, VAL_TYPEID - VAL, vt_typeid(vt));
        match vt {
            VT_STRING => std_string_from_bytes(v, b""),
            // optional<GeoPoint>(): only the engaged flag
            VT_OPT_GEOPOINT => wr::<u8>(v, 0x18, 0),
            _ => core::ptr::write_bytes(v, 0, vt_size(vt)),
        }
    }
}

/// `value.move<T>(that)`: `emplace<T>(std::move(that.as<T>()))`, then
/// `that.destroy<T>()`.
///
/// # Safety
///
/// `v` points to an empty variant value slot and `that` to a slot that
/// holds a value of kind `vt`, left empty.
unsafe fn val_move(v: *mut u8, that: *mut u8, vt: u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if vt == VT_NONE {
            return;
        }
        wr(v, VAL_TYPEID - VAL, vt_typeid(vt));
        if vt == VT_STRING {
            s_move_construct(v, that);
            std_string_dispose(that);
        } else {
            core::ptr::copy_nonoverlapping(that, v, vt_size(vt));
        }
        wr::<*const u8>(that, VAL_TYPEID - VAL, null_mut());
    }
}

/// `value.destroy<T>()`
///
/// # Safety
///
/// `v` points to a variant value slot that holds a value of kind `vt`.
unsafe fn val_destroy(v: *mut u8, vt: u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if vt == VT_NONE {
            return;
        }
        if vt == VT_STRING {
            std_string_dispose(v);
        }
        wr::<*const u8>(v, VAL_TYPEID - VAL, null_mut());
    }
}

/// # Safety
///
/// `sym` points to a live symbol.
#[inline]
unsafe fn as_ptr(sym: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(sym, VAL)
    }
}
/// # Safety
///
/// `sym` points to a live symbol and `p` points to storage of the kind the name
/// gives.
#[inline]
unsafe fn set_ptr(sym: *mut u8, p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(sym, VAL, p)
    }
}
/// # Safety
///
/// `sym` points to a live symbol.
#[inline]
unsafe fn as_str(sym: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        sym.add(VAL)
    }
}

// --- stack symbols -----------------------------------------------------------

/// `by_state::kind()`
///
/// # Safety
///
/// `sym` points to a live symbol.
#[inline]
unsafe fn ss_kind(sym: *const u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let s: u8 = rd(sym, SS_STATE);
        if s == 0 {
            SYM_YYEMPTY
        } else {
            YYSTOS[s as usize] as i32
        }
    }
}

/// `stack_symbol_type()` into raw storage: state 0, value zeroed.
///
/// # Safety
///
/// `sym` points to a live symbol.
unsafe fn ss_init(sym: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(sym, SS_STATE, 0);
        core::ptr::write_bytes(sym.add(VAL), 0, 0x20);
        wr::<*const u8>(sym, VAL_TYPEID, null_mut());
    }
}

/// `basic_symbol<by_state>::clear()` (also the destructor).
///
/// # Safety
///
/// `sym` points to a live symbol.
unsafe fn ss_clear(sym: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        val_destroy(sym.add(VAL), kind_vt(ss_kind(sym)));
        wr::<u8>(sym, SS_STATE, 0);
    }
}

/// `stack_symbol_type(stack_symbol_type&& that)` into raw storage.
///
/// # Safety
///
/// `sym` points to a live symbol and `that` points to a live symbol.
unsafe fn ss_move_construct(sym: *mut u8, that: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(sym, SS_STATE, rd(that, SS_STATE));
        core::ptr::write_bytes(sym.add(VAL), 0, 0x20);
        wr::<*const u8>(sym, VAL_TYPEID, null_mut());
        val_move(sym.add(VAL), that.add(VAL), kind_vt(ss_kind(that)));
        wr::<u8>(that, SS_STATE, 0);
    }
}

/// `basic_symbol<by_state>::move(basic_symbol& s)`
///
/// # Safety
///
/// `sym` points to a live symbol and `s` points to a live symbol.
unsafe fn ss_move(sym: *mut u8, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(sym, SS_STATE, rd(s, SS_STATE));
        wr::<u8>(s, SS_STATE, 0);
        val_move(sym.add(VAL), s.add(VAL), kind_vt(ss_kind(sym)));
    }
}

/// `basic_symbol<by_kind>::clear()` (also the destructor).
///
/// # Safety
///
/// `la` points to a live lookahead symbol.
unsafe fn la_clear(la: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        val_destroy(la.add(VAL), kind_vt(rd(la, SYM_KIND)));
        wr::<i32>(la, SYM_KIND, SYM_YYEMPTY);
    }
}

/// A `symbol_type` on the Rust stack (destroyed on unwind). A string value
/// points into the symbol itself, so it never moves once filled: no
/// `drop(x)`, only scope ends.
#[repr(C, align(16))]
struct Lookahead([u8; SS]);
impl Lookahead {
    /// `symbol_type()`: empty.
    fn new() -> Self {
        let mut s = Lookahead([0; SS]);
        // SAFETY: `SYM_KIND` lies inside the symbol buffer.
        unsafe { wr::<i32>(s.0.as_mut_ptr(), SYM_KIND, SYM_YYEMPTY) };
        s
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}
impl Drop for Lookahead {
    fn drop(&mut self) {
        // SAFETY: `new` built the symbol; its value matches its kind.
        unsafe { la_clear(self.p()) }
    }
}

const _: () = assert!(core::mem::size_of::<Lookahead>() == SS && core::mem::align_of::<Lookahead>() == 16);

/// A `stack_symbol_type` on the Rust stack (destroyed on unwind; never
/// moved once filled, as above).
#[repr(C, align(16))]
struct StackSym([u8; SS]);
impl StackSym {
    fn new() -> Self {
        let mut s = StackSym([0; SS]);
        // SAFETY: the buffer has room for a stack symbol.
        unsafe { ss_init(s.0.as_mut_ptr()) };
        s
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
}
impl Drop for StackSym {
    fn drop(&mut self) {
        // SAFETY: `new` built the symbol; its value matches its state.
        unsafe { ss_clear(self.p()) }
    }
}
const _: () = assert!(core::mem::size_of::<StackSym>() == SS && core::mem::align_of::<StackSym>() == 16);

// --- the stack ---------------------------------------------------------------

/// # Safety
///
/// `p` points to storage of the kind the name gives.
#[inline]
unsafe fn st_begin(p: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(p, P_STACK)
    }
}
/// # Safety
///
/// `p` points to storage of the kind the name gives.
#[inline]
unsafe fn st_end(p: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(p, P_STACK + 8)
    }
}
/// # Safety
///
/// `p` points to storage of the kind the name gives.
#[inline]
unsafe fn st_size(p: *const u8) -> usize {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (st_end(p) as usize - st_begin(p) as usize) / SS
    }
}
/// `yystack_[i]`, counted from the top.
///
/// # Safety
///
/// `p` points to storage of the kind the name gives.
#[inline]
unsafe fn st_at(p: *const u8, i: usize) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        st_end(p).sub((i + 1) * SS)
    }
}

/// `stack::push(T&& t)`: `seq_.push_back(T())`, then `operator[](0).move(t)`.
///
/// # Safety
///
/// `p` points to storage of the kind the name gives and `t` points to a live
/// symbol.
unsafe fn st_push(p: *mut u8, t: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut tmp = StackSym::new();
        let begin = st_begin(p);
        let end = st_end(p);
        let cap: *mut u8 = rd(p, P_STACK + 16);
        if end != cap {
            ss_move_construct(end, tmp.p());
            wr(p, P_STACK + 8, end.add(SS));
        } else {
            // _M_realloc_insert(end(), T&&): the new element, then the old ones
            // moved over (no noexcept move, no copy).
            let n = (end as usize - begin as usize) / SS;
            let max = isize::MAX as usize / SS;
            if n == max {
                crate::sort_descriptor::throw_length_error(b"vector::_M_realloc_insert\0");
            }
            let len = (n + n.max(1)).min(max);
            let nb = operator_new(len * SS);
            ss_move_construct(nb.add(n * SS), tmp.p());
            for i in 0..n {
                ss_move_construct(nb.add(i * SS), begin.add(i * SS));
            }
            for i in 0..n {
                ss_clear(begin.add(i * SS));
            }
            if !begin.is_null() {
                operator_delete(begin, cap as usize - begin as usize);
            }
            wr(p, P_STACK, nb);
            wr(p, P_STACK + 8, nb.add((n + 1) * SS));
            wr(p, P_STACK + 16, nb.add(len * SS));
        }
        // the temporary dies here (destroyed in place: it may not move)
        ss_clear(tmp.p());
        ss_move(st_at(p, 0), t);
    }
}

/// `stack::pop(n)`
///
/// # Safety
///
/// `p` points to storage of the kind the name gives.
unsafe fn st_pop(p: *mut u8, n: usize) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        for _ in 0..n {
            let e = st_end(p).sub(SS);
            wr(p, P_STACK + 8, e);
            ss_clear(e);
        }
    }
}

/// `stack::clear()`
///
/// # Safety
///
/// `p` points to storage of the kind the name gives.
unsafe fn st_clear(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = st_begin(p);
        let e = st_end(p);
        let mut x = b;
        while x != e {
            ss_clear(x);
            x = x.add(SS);
        }
        wr(p, P_STACK + 8, b);
    }
}

// --- syntax_error ------------------------------------------------------------

/// `parser::syntax_error::~syntax_error()` (base object)
///
/// # Safety
///
/// `this` points to a live `syntax_error`.
#[export_name = "_ZN2yy6parser12syntax_errorD2Ev"]
pub unsafe extern "C" fn syntax_error_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, core::ptr::addr_of!(SYNTAX_ERROR_TV).add(16));
        runtime_error_d2(this);
    }
}
/// `parser::syntax_error::~syntax_error()` (complete object)
///
/// # Safety
///
/// `this` points to a live `syntax_error`.
#[export_name = "_ZN2yy6parser12syntax_errorD1Ev"]
pub unsafe extern "C" fn syntax_error_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        syntax_error_d2(this)
    }
}
/// `parser::syntax_error::~syntax_error()` (deleting)
///
/// # Safety
///
/// `this` points to a live `syntax_error`.
#[export_name = "_ZN2yy6parser12syntax_errorD0Ev"]
pub unsafe extern "C" fn syntax_error_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        syntax_error_d2(this);
        operator_delete(this, SYNTAX_ERROR_SIZE);
    }
}

/// `throw yy::parser::syntax_error(msg)` with a string literal: the exception
/// first, then the temporary `std::string`, the `runtime_error` copy, the
/// temporary freed.
fn throw_syntax_error(msg: &[u8]) -> ! {
    // SAFETY: the message string is guarded until the exception copies it.
    unsafe {
        let pe = PendingException::new(SYNTAX_ERROR_SIZE);
        let mut m = StrGuard::new();
        std_string_from_bytes(m.p(), msg);
        m.arm();
        runtime_error_c2_string(pe.ptr(), m.p());
        wr(pe.ptr(), 0, core::ptr::addr_of!(SYNTAX_ERROR_TV).add(16));
        m.destroy();
        pe.throw(core::ptr::addr_of!(SYNTAX_ERROR_TI), syntax_error_d1)
    }
}

// --- the parser object -------------------------------------------------------

/// `parser::parser(ParserDriver& drv, void* scanner)`
///
/// # Safety
///
/// `this` points to a live `yy::parser`, `drv` points to a live `ParserDriver`
/// and `scanner` points to a live scanner.
#[export_name = "_ZN2yy6parserC2ERN5realm12query_parser12ParserDriverEPv"]
pub unsafe extern "C-unwind" fn parser_c2(this: *mut u8, drv: *mut u8, scanner: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, core::ptr::addr_of!(PARSER_TV).add(16));
        wr::<i32>(this, P_DEBUG, 0);
        wr(this, P_CDEBUG, core::ptr::addr_of!(CERR));
        wr::<usize>(this, P_STACK, 0);
        wr::<usize>(this, P_STACK + 8, 0);
        wr::<usize>(this, P_STACK + 16, 0);
        let b = operator_new(STACK_INIT * SS);
        wr(this, P_STACK, b);
        wr(this, P_STACK + 16, b.add(STACK_INIT * SS));
        for i in 0..STACK_INIT {
            ss_init(b.add(i * SS));
        }
        wr(this, P_STACK + 8, b.add(STACK_INIT * SS));
        wr(this, P_DRV, drv);
        wr(this, P_SCANNER, scanner);
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser`, `drv` points to a live `ParserDriver`
/// and `scanner` points to a live scanner.
#[export_name = "_ZN2yy6parserC1ERN5realm12query_parser12ParserDriverEPv"]
pub unsafe extern "C-unwind" fn parser_c1(this: *mut u8, drv: *mut u8, scanner: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parser_c2(this, drv, scanner)
    }
}

/// `parser::~parser()`
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZN2yy6parserD2Ev"]
pub unsafe extern "C" fn parser_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, core::ptr::addr_of!(PARSER_TV).add(16));
        let b = st_begin(this);
        let e = st_end(this);
        let mut x = b;
        while x != e {
            ss_clear(x);
            x = x.add(SS);
        }
        if !b.is_null() {
            operator_delete(b, rd::<usize>(this, P_STACK + 16) - b as usize);
        }
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZN2yy6parserD1Ev"]
pub unsafe extern "C" fn parser_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parser_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZN2yy6parserD0Ev"]
pub unsafe extern "C" fn parser_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        parser_d2(this);
        operator_delete(this, PARSER_SIZE);
    }
}

/// `parser::operator()()`: the virtual `parse()`.
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZN2yy6parserclEv"]
pub unsafe extern "C-unwind" fn parser_call(this: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8) -> i32 = vslot(this, 2);
        f(this)
    }
}

/// # Safety
///
/// `this` points to a live `yy::parser`.
#[inline]
unsafe fn vslot<F: Copy>(this: *const u8, i: usize) -> F {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let vt: *const F = rd(this, 0);
        *vt.add(i)
    }
}

/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZNK2yy6parser12debug_streamEv"]
pub unsafe extern "C" fn debug_stream(this: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, P_CDEBUG)
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser` and `o` points to a live
/// `std::ostream`.
#[export_name = "_ZN2yy6parser16set_debug_streamERSo"]
pub unsafe extern "C" fn set_debug_stream(this: *mut u8, o: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, P_CDEBUG, o)
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZNK2yy6parser11debug_levelEv"]
pub unsafe extern "C" fn debug_level(this: *const u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(this, P_DEBUG)
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZN2yy6parser15set_debug_levelEi"]
pub unsafe extern "C" fn set_debug_level(this: *mut u8, l: i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, P_DEBUG, l)
    }
}

// by_state / stack_symbol_type members (out-of-line copies)

/// # Safety
///
/// `this` points to a live `by_state`.
#[export_name = "_ZN2yy6parser8by_stateC2Ev"]
pub unsafe extern "C" fn by_state_c2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, 0)
    }
}
/// # Safety
///
/// `this` points to a live `by_state`.
#[export_name = "_ZN2yy6parser8by_stateC1Ev"]
pub unsafe extern "C" fn by_state_c1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, 0)
    }
}
/// # Safety
///
/// `this` points to a live `by_state` and `that` points to a live symbol.
#[export_name = "_ZN2yy6parser8by_stateC2ERKS0_"]
pub unsafe extern "C" fn by_state_copy_c2(this: *mut u8, that: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, rd(that, 0))
    }
}
/// # Safety
///
/// `this` points to a live `by_state` and `that` points to a live symbol.
#[export_name = "_ZN2yy6parser8by_stateC1ERKS0_"]
pub unsafe extern "C" fn by_state_copy_c1(this: *mut u8, that: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, rd(that, 0))
    }
}
/// # Safety
///
/// `this` points to a live `by_state`.
#[export_name = "_ZN2yy6parser8by_state5clearEv"]
pub unsafe extern "C" fn by_state_clear(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, 0)
    }
}
/// # Safety
///
/// `this` points to a live `by_state` and `that` points to a live symbol.
#[export_name = "_ZN2yy6parser8by_state4moveERS0_"]
pub unsafe extern "C" fn by_state_move(this: *mut u8, that: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, rd(that, 0));
        wr::<u8>(that, 0, 0);
    }
}
/// # Safety
///
/// `this` points to a live `by_state`.
#[export_name = "_ZN2yy6parser8by_stateC2Eh"]
pub unsafe extern "C" fn by_state_state_c2(this: *mut u8, s: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, s as u8)
    }
}
/// # Safety
///
/// `this` points to a live `by_state`.
#[export_name = "_ZN2yy6parser8by_stateC1Eh"]
pub unsafe extern "C" fn by_state_state_c1(this: *mut u8, s: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, 0, s as u8)
    }
}
/// # Safety
///
/// `this` points to a live `by_state`.
#[export_name = "_ZNK2yy6parser8by_state4kindEv"]
pub unsafe extern "C" fn by_state_kind(this: *const u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ss_kind(this)
    }
}
/// # Safety
///
/// `this` points to a live `stack_symbol_type`.
#[export_name = "_ZN2yy6parser17stack_symbol_typeC2Ev"]
pub unsafe extern "C" fn stack_symbol_type_c2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ss_init(this)
    }
}
/// # Safety
///
/// `this` points to a live `stack_symbol_type`.
#[export_name = "_ZN2yy6parser17stack_symbol_typeC1Ev"]
pub unsafe extern "C" fn stack_symbol_type_c1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ss_init(this)
    }
}
/// # Safety
///
/// `this` points to a live `stack_symbol_type` and `that` points to a live
/// symbol.
#[export_name = "_ZN2yy6parser17stack_symbol_typeC2EOS1_"]
pub unsafe extern "C" fn stack_symbol_type_move_c2(this: *mut u8, that: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ss_move_construct(this, that)
    }
}
/// # Safety
///
/// `this` points to a live `stack_symbol_type` and `that` points to a live
/// symbol.
#[export_name = "_ZN2yy6parser17stack_symbol_typeC1EOS1_"]
pub unsafe extern "C" fn stack_symbol_type_move_c1(this: *mut u8, that: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ss_move_construct(this, that)
    }
}
/// `stack_symbol_type(state_type s, symbol_type&& that)`
///
/// # Safety
///
/// `this` points to a live `stack_symbol_type` and `that` points to a live
/// symbol.
#[export_name = "_ZN2yy6parser17stack_symbol_typeC2EhONS0_11symbol_typeE"]
pub unsafe extern "C" fn stack_symbol_type_sym_c2(this: *mut u8, s: u32, that: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr::<u8>(this, SS_STATE, s as u8);
        core::ptr::write_bytes(this.add(VAL), 0, 0x20);
        wr::<*const u8>(this, VAL_TYPEID, null_mut());
        val_move(this.add(VAL), that.add(VAL), kind_vt(rd(that, SYM_KIND)));
        wr::<i32>(that, SYM_KIND, SYM_YYEMPTY);
    }
}
/// # Safety
///
/// `this` points to a live `stack_symbol_type` and `that` points to a live
/// symbol.
#[export_name = "_ZN2yy6parser17stack_symbol_typeC1EhONS0_11symbol_typeE"]
pub unsafe extern "C" fn stack_symbol_type_sym_c1(this: *mut u8, s: u32, that: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        stack_symbol_type_sym_c2(this, s, that)
    }
}
/// # Safety
///
/// `this` points to a live `basic_symbol`.
#[export_name = "_ZN2yy6parser12basic_symbolINS0_7by_kindEE5clearEv"]
pub unsafe extern "C" fn basic_symbol_by_kind_clear(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        la_clear(this)
    }
}
/// # Safety
///
/// `this` points to a live `basic_symbol`.
#[export_name = "_ZN2yy6parser12basic_symbolINS0_8by_stateEE5clearEv"]
pub unsafe extern "C" fn basic_symbol_by_state_clear(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ss_clear(this)
    }
}

/// `stack::push(stack_symbol_type&&)`
///
/// # Safety
///
/// `stack` points to a live parser stack and `t` points to a live symbol.
#[export_name = "_ZN2yy6parser5stackINS0_17stack_symbol_typeESt6vectorIS2_SaIS2_EEE4pushEOS2_"]
pub unsafe extern "C-unwind" fn stack_push_export(stack: *mut u8, t: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        st_push(stack.sub(P_STACK), t)
    }
}

/// `parser::yypush_(const char* m, stack_symbol_type&& sym)`
///
/// # Safety
///
/// `this` points to a live `yy::parser`, `m` points to a live `std::string` and
/// `sym` points to a live symbol.
#[export_name = "_ZN2yy6parser7yypush_EPKcONS0_17stack_symbol_typeE"]
pub unsafe extern "C-unwind" fn yypush_ss(this: *mut u8, m: *const c_char, sym: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if !m.is_null() {
            symbol_print(this, m, sym, true);
        }
        st_push(this, sym);
    }
}

/// `parser::yypush_(const char* m, state_type s, symbol_type&& sym)`
///
/// # Safety
///
/// `this` points to a live `yy::parser`, `m` points to a live `std::string` and
/// `sym` points to a live symbol.
#[export_name = "_ZN2yy6parser7yypush_EPKchONS0_11symbol_typeE"]
pub unsafe extern "C-unwind" fn yypush_sym(this: *mut u8, m: *const c_char, s: u32, sym: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut t = StackSym::new();
        stack_symbol_type_sym_c2(t.p(), s, sym);
        yypush_ss(this, m, t.p());
    }
}

/// `parser::yypop_(int n)`
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZN2yy6parser6yypop_Ei"]
pub unsafe extern "C" fn yypop_(this: *mut u8, n: i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        st_pop(this, n as usize)
    }
}

/// `parser::yy_lr_goto_state_(state_type yystate, int yysym)`
#[export_name = "_ZN2yy6parser17yy_lr_goto_state_Ehi"]
pub extern "C" fn yy_lr_goto_state_(state: u32, sym: i32) -> u32 {
    let state = state as u8 as i32;
    let i = (sym - YYNTOKENS) as usize;
    let r = YYPGOTO[i] as i32 + state;
    if (0..=YYLAST).contains(&r) && YYCHECK[r as usize] as i32 == state {
        YYTABLE[r as usize] as u32
    } else {
        YYDEFGOTO[i] as u32
    }
}
#[export_name = "_ZN2yy6parser25yy_pact_value_is_default_Ei"]
pub extern "C" fn yy_pact_value_is_default_(v: i32) -> bool {
    v == YYPACT_NINF as i32
}
#[export_name = "_ZN2yy6parser24yy_table_value_is_error_Ei"]
pub extern "C" fn yy_table_value_is_error_(v: i32) -> bool {
    v == YYTABLE_NINF as i32
}

// --- error messages ----------------------------------------------------------

/// `parser::error(const std::string& m)`: `drv.error(m)`.
///
/// # Safety
///
/// `this` points to a live `yy::parser` and `m` points to a live `std::string`.
#[export_name = "_ZN2yy6parser5errorERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
pub unsafe extern "C-unwind" fn error_string(this: *mut u8, m: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let drv: *mut u8 = rd(this, P_DRV);
        // error_string = err (_M_assign; never itself here)
        let es = drv.add(DRV_ERROR_STRING);
        if es as *const u8 != m {
            s_copy_assign(es, s_bytes(m));
        }
        wr::<u8>(drv, DRV_PARSE_ERROR, 1);
    }
}

/// The virtual `error(const std::string&)`.
///
/// # Safety
///
/// `this` points to a live `yy::parser` and `m` points to a live `std::string`.
unsafe fn call_error(this: *mut u8, m: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8) = vslot(this, 3);
        f(this, m)
    }
}

/// `parser::error(const syntax_error& yyexc)`: `error(yyexc.what())`.
///
/// # Safety
///
/// `this` points to a live `yy::parser` and `e` points to a live
/// `syntax_error`.
#[export_name = "_ZN2yy6parser5errorERKNS0_12syntax_errorE"]
pub unsafe extern "C-unwind" fn error_syntax_error(this: *mut u8, e: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let what: unsafe extern "C-unwind" fn(*const u8) -> *const c_char = vslot(e, 2);
        let w = what(e);
        let mut s = StrGuard::new();
        std_string_from_bytes(s.p(), core::ffi::CStr::from_ptr(w).to_bytes());
        s.arm();
        call_error(this, s.p());
        s.destroy();
    }
}

/// `parser::yytnamerr_(const char* yystr)`
///
/// # Safety
///
/// `ret` points to storage for the result and `yystr` points to a C string.
#[export_name = "_ZN2yy6parser10yytnamerr_B5cxx11EPKc"]
pub unsafe extern "C-unwind" fn yytnamerr_(ret: *mut u8, yystr: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if *yystr == b'"' {
            let mut yyr = StrGuard::new();
            std_string_from_bytes(yyr.p(), b"");
            yyr.arm();
            let mut p = yystr;
            loop {
                p = p.add(1);
                match *p {
                    b'\'' | b',' => break,
                    b'\\' => {
                        p = p.add(1);
                        if *p != b'\\' {
                            break;
                        }
                        crate::serializer::string_push_back(yyr.p(), *p);
                    }
                    b'"' => {
                        s_move_construct(ret, yyr.p());
                        yyr.destroy();
                        return ret;
                    }
                    c => crate::serializer::string_push_back(yyr.p(), c),
                }
            }
            yyr.destroy();
        }
        std_string_from_bytes(ret, core::ffi::CStr::from_ptr(yystr as *const c_char).to_bytes());
        ret
    }
}

/// `yytname_[k]` as a C string.
fn tname(k: i32) -> *const u8 {
    YYTNAME[k as usize].as_ptr() as *const u8
}

/// `parser::symbol_name(symbol_kind_type yysymbol)`
///
/// # Safety
///
/// `ret` points to storage for the result.
#[export_name = "_ZN2yy6parser11symbol_nameB5cxx11ENS0_11symbol_kind16symbol_kind_typeE"]
pub unsafe extern "C-unwind" fn symbol_name(ret: *mut u8, k: i32) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        yytnamerr_(ret, tname(k))
    }
}

/// `parser::context::context(const parser&, const symbol_type&)`
///
/// # Safety
///
/// `this` points to a live `context`, `parser` points to a live `yy::parser`
/// and `la` points to a live lookahead symbol.
#[export_name = "_ZN2yy6parser7contextC2ERKS0_RKNS0_11symbol_typeE"]
pub unsafe extern "C" fn context_c2(this: *mut u8, parser: *const u8, la: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, parser);
        wr(this, 8, la);
    }
}
/// # Safety
///
/// `this` points to a live `context`, `parser` points to a live `yy::parser`
/// and `la` points to a live lookahead symbol.
#[export_name = "_ZN2yy6parser7contextC1ERKS0_RKNS0_11symbol_typeE"]
pub unsafe extern "C" fn context_c1(this: *mut u8, parser: *const u8, la: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        context_c2(this, parser, la)
    }
}

/// `parser::context::expected_tokens(symbol_kind_type yyarg[], int yyargn)`
///
/// # Safety
///
/// `this` points to a live `yy::parser` and `yyarg` points to room for `yyargn`
/// ints.
#[export_name = "_ZNK2yy6parser7context15expected_tokensEPNS0_11symbol_kind16symbol_kind_typeEi"]
pub unsafe extern "C" fn expected_tokens(this: *const u8, yyarg: *mut i32, yyargn: i32) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let parser: *const u8 = rd(this, 0);
        let mut count = 0i32;
        let state: u8 = rd(st_at(parser, 0), SS_STATE);
        let yyn = YYPACT[state as usize] as i32;
        if !yy_pact_value_is_default_(yyn) {
            let xbegin = if yyn < 0 { -yyn } else { 0 };
            let checklim = YYLAST - yyn + 1;
            let xend = if checklim < YYNTOKENS { checklim } else { YYNTOKENS };
            for x in xbegin..xend {
                let i = (x + yyn) as usize;
                if YYCHECK[i] as i32 == x && x != SYM_YYERROR && !yy_table_value_is_error_(YYTABLE[i] as i32) {
                    if yyarg.is_null() {
                        count += 1;
                    } else if count == yyargn {
                        return 0;
                    } else {
                        *yyarg.add(count as usize) = x;
                        count += 1;
                    }
                }
            }
        }
        if !yyarg.is_null() && count == 0 && 0 < yyargn {
            *yyarg = SYM_YYEMPTY;
        }
        count
    }
}

/// `parser::yy_syntax_error_arguments_(const context&, symbol_kind_type[], int)`
///
/// # Safety
///
/// `ctx` points to a live `context` and `yyarg` points to room for `yyargn`
/// ints.
#[export_name = "_ZNK2yy6parser26yy_syntax_error_arguments_ERKNS0_7contextEPNS0_11symbol_kind16symbol_kind_typeEi"]
pub unsafe extern "C" fn yy_syntax_error_arguments_(_this: *const u8, ctx: *const u8, yyarg: *mut i32, yyargn: i32) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let la: *const u8 = rd(ctx, 8);
        let k: i32 = rd(la, SYM_KIND);
        if k != SYM_YYEMPTY {
            if !yyarg.is_null() {
                *yyarg = k;
            }
            let n = expected_tokens(ctx, if yyarg.is_null() { yyarg } else { yyarg.add(1) }, yyargn - 1);
            return n + 1;
        }
        0
    }
}

/// `parser::yysyntax_error_(const context&)`
///
/// # Safety
///
/// `ret` points to storage for the result, `this` points to a live `yy::parser`
/// and `ctx` points to a live `context`.
#[export_name = "_ZNK2yy6parser15yysyntax_error_B5cxx11ERKNS0_7contextE"]
pub unsafe extern "C-unwind" fn yysyntax_error_(ret: *mut u8, this: *const u8, ctx: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut yyarg = [0i32; 5];
        let count = yy_syntax_error_arguments_(this, ctx, yyarg.as_mut_ptr(), 5);
        let format: &[u8] = match count {
            1 => b"syntax error, unexpected %s",
            2 => b"syntax error, unexpected %s, expecting %s",
            3 => b"syntax error, unexpected %s, expecting %s or %s",
            4 => b"syntax error, unexpected %s, expecting %s or %s or %s",
            5 => b"syntax error, unexpected %s, expecting %s or %s or %s or %s",
            _ => b"syntax error",
        };
        std_string_from_bytes(ret, b"");
        struct G(*mut u8, bool);
        impl Drop for G {
            fn drop(&mut self) {
                if self.1 {
                    // SAFETY: an armed guard points to the built string.
                    unsafe { std_string_dispose(self.0) }
                }
            }
        }
        let mut g = G(ret, true);
        let mut yyi = 0;
        let mut i = 0;
        while i < format.len() {
            if format[i] == b'%' && i + 1 < format.len() && format[i + 1] == b's' && yyi < count {
                let mut name = StrGuard::new();
                symbol_name(name.p(), yyarg[yyi as usize]);
                name.arm();
                yyi += 1;
                s_append(ret, s_bytes(name.p()));
                name.destroy();
                i += 1;
            } else {
                crate::serializer::string_push_back(ret, format[i]);
            }
            i += 1;
        }
        g.1 = false;
        ret
    }
}

// --- debug output ------------------------------------------------------------

/// # Safety
///
/// `os` points to a live `std::ostream`.
unsafe fn os_str(os: *mut u8, s: &[u8]) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        ostream_insert(os, s.as_ptr(), s.len() as isize)
    }
}

/// `yy_print_(yyo, yysym)`; `stack` tells a stack symbol from a lookahead.
///
/// # Safety
///
/// `this` points to a live `yy::parser`, `yyo` points to a live `std::ostream`
/// and `sym` points to a live symbol.
unsafe fn yy_print(this: *const u8, yyo: *mut u8, sym: *mut u8, stack: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let kind = if stack { ss_kind(sym) } else { rd(sym, SYM_KIND) };
        if kind == SYM_YYEMPTY {
            ostream_cstr(yyo, c"empty symbol".as_ptr());
            return;
        }
        let _ = this;
        let o = ostream_cstr(yyo, if kind < YYNTOKENS { c"token".as_ptr() } else { c"nterm".as_ptr() });
        let o = ostream_char(o, b' ' as u32);
        let mut name = StrGuard::new();
        symbol_name(name.p(), kind);
        name.arm();
        let o = os_str(o, s_bytes(name.p()));
        ostream_cstr(o, c" (".as_ptr());
        name.destroy();
        let v = sym.add(VAL);
        if kind == SYM_YYERROR || kind == SYM_YYUNDEF || kind == YYNTOKENS {
            // no printer
        } else {
            match kind_vt(kind) {
                VT_NONE => {
                    ostream_cstr(yyo, c"<>".as_ptr());
                }
                VT_STRING => {
                    os_str(yyo, s_bytes(v));
                }
                VT_PTR => {
                    ostream_ptr(yyo, rd(v, 0));
                }
                VT_COMPARE_TYPE => {
                    let sv = string_for_op(rd::<u8>(v, 0) as u32);
                    ostream_insert(yyo, sv.data, sv.len as isize);
                }
                VT_BOOL => {
                    ostream_bool(yyo, rd::<u8>(v, 0) as u32);
                }
                VT_DOUBLE => {
                    ostream_double(yyo, rd(v, 0));
                }
                VT_INT => {
                    ostream_int(yyo, rd(v, 0));
                }
                VT_OPT_GEOPOINT => {
                    if rd::<u8>(v, 0x18) == 0 {
                        ostream_cstr(yyo, c"null".as_ptr());
                    } else {
                        let o = ostream_cstr(yyo, c"['".as_ptr());
                        let o = ostream_double(o, rd(v, 0));
                        let o = ostream_cstr(o, c"', '".as_ptr());
                        ostream_double(o, rd(v, 8));
                        let alt: f64 = rd(v, 0x10);
                        if !alt.is_nan() {
                            let o = ostream_cstr(yyo, c"', '".as_ptr());
                            ostream_double(o, alt);
                        }
                        ostream_cstr(yyo, c"']".as_ptr());
                    }
                }
                _ => {}
            }
        }
        ostream_char(yyo, b')' as u32);
    }
}

/// `YY_SYMBOL_PRINT(title, sym)`: `*yycdebug_ << title << ' '`, then
/// `yy_print_`, then `'\n'`, when debugging.
///
/// # Safety
///
/// `this` points to a live `yy::parser`, `title` points to a C string and `sym`
/// points to a live symbol.
unsafe fn symbol_print(this: *const u8, title: *const c_char, sym: *mut u8, stack: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<i32>(this, P_DEBUG) != 0 {
            let os: *mut u8 = rd(this, P_CDEBUG);
            let o = ostream_cstr(os, title);
            ostream_char(o, b' ' as u32);
            yy_print(this, os, sym, stack);
            ostream_char(os, b'\n' as u32);
        }
    }
}

/// `YYCDEBUG << s` when debugging.
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
unsafe fn cdebug(this: *const u8, s: &core::ffi::CStr) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<i32>(this, P_DEBUG) != 0 {
            ostream_cstr(rd(this, P_CDEBUG), s.as_ptr());
        }
    }
}

/// `parser::yy_stack_print_()`
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZNK2yy6parser15yy_stack_print_Ev"]
pub unsafe extern "C-unwind" fn yy_stack_print_(this: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let os: *mut u8 = rd(this, P_CDEBUG);
        ostream_cstr(os, c"Stack now".as_ptr());
        let mut x = st_begin(this);
        while x != st_end(this) {
            let o = ostream_char(rd(this, P_CDEBUG), b' ' as u32);
            ostream_int(o, rd::<u8>(x, SS_STATE) as i32);
            x = x.add(SS);
        }
        ostream_char(rd(this, P_CDEBUG), b'\n' as u32);
    }
}

/// `parser::yy_reduce_print_(int yyrule)`
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZNK2yy6parser16yy_reduce_print_Ei"]
pub unsafe extern "C-unwind" fn yy_reduce_print_(this: *const u8, rule: i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let lno = YYRLINE[rule as usize] as i32;
        let nrhs = YYR2[rule as usize] as i32;
        let os: *mut u8 = rd(this, P_CDEBUG);
        let o = ostream_cstr(os, c"Reducing stack by rule ".as_ptr());
        let o = ostream_int(o, rule - 1);
        let o = ostream_cstr(o, c" (line ".as_ptr());
        let o = ostream_int(o, lno);
        ostream_cstr(o, c"):\n".as_ptr());
        for i in 0..nrhs {
            if rd::<i32>(this, P_DEBUG) != 0 {
                let os: *mut u8 = rd(this, P_CDEBUG);
                let o = ostream_cstr(os, c"   $".as_ptr());
                let o = ostream_int(o, i + 1);
                let o = ostream_cstr(o, c" =".as_ptr());
                ostream_char(o, b' ' as u32);
                yy_print(this, os, st_at(this, (nrhs - (i + 1)) as usize), true);
                ostream_char(os, b'\n' as u32);
            }
        }
    }
}

/// # Safety
///
/// `this` points to a live `yy::parser`.
unsafe fn stack_print(this: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<i32>(this, P_DEBUG) != 0 {
            let f: unsafe extern "C-unwind" fn(*const u8) = vslot(this, 6);
            f(this)
        }
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser`.
unsafe fn reduce_print(this: *const u8, rule: i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<i32>(this, P_DEBUG) != 0 {
            let f: unsafe extern "C-unwind" fn(*const u8, i32) = vslot(this, 5);
            f(this, rule)
        }
    }
}

// --- nodes -------------------------------------------------------------------

/// `m_store.push_back(std::move(owned))` on the driver's node store
/// (`std::vector<std::unique_ptr<ParserNode>>`); if that throws, `owned`
/// deletes the node (virtual destructor).
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `node` points to a live node.
unsafe fn store_push(drv: *mut u8, node: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        struct Owned(*mut u8);
        impl Drop for Owned {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: a non-null pointer is an owned node; slot 1 is its deleting destructor.
                    unsafe {
                        let d0: unsafe extern "C" fn(*mut u8) = vslot(self.0, 1);
                        d0(self.0)
                    }
                }
            }
        }
        let mut owned = Owned(node);
        let v = drv.add(DRV_STORE);
        let begin: *mut *mut u8 = rd(v, 0);
        let end: *mut *mut u8 = rd(v, 8);
        let cap: *mut *mut u8 = rd(v, 16);
        if end != cap {
            *end = node;
            wr(v, 8, end.add(1));
        } else {
            let n = end.offset_from(begin) as usize;
            let max = isize::MAX as usize / 8;
            if n == max {
                crate::sort_descriptor::throw_length_error(b"vector::_M_realloc_insert\0");
            }
            let len = (n + n.max(1)).min(max);
            let nb = operator_new(len * 8) as *mut *mut u8;
            *nb.add(n) = node;
            for i in 0..n {
                *nb.add(i) = *begin.add(i);
            }
            if !begin.is_null() {
                operator_delete(begin as *mut u8, cap as usize - begin as usize);
            }
            wr(v, 0, nb);
            wr(v, 8, nb.add(n + 1));
            wr(v, 16, nb.add(len));
        }
        owned.0 = null_mut();
    }
}

/// `make_unique<T>(...)`'s storage: freed (`operator delete(p, size)`) if the
/// constructor throws.
struct NewGuard(*mut u8, usize);
impl NewGuard {
    fn new(size: usize) -> Self {
        // SAFETY: `operator new` takes any size (it throws on failure).
        NewGuard(unsafe { operator_new(size) }, size)
    }
    fn done(mut self) -> *mut u8 {
        let p = self.0;
        self.0 = null_mut();
        p
    }
}
impl Drop for NewGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a non-null pointer is the guarded allocation of that size.
            unsafe { operator_delete(self.0, self.1) }
        }
    }
}

/// `std::vector<T*>::emplace_back(x)` on a vector at `v`.
///
/// # Safety
///
/// `v` points to a live `std::vector` of node pointers and `x` to a live node.
unsafe fn ptrvec_push(v: *mut u8, x: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let begin: *mut *mut u8 = rd(v, 0);
        let end: *mut *mut u8 = rd(v, 8);
        let cap: *mut *mut u8 = rd(v, 16);
        if end != cap {
            *end = x;
            wr(v, 8, end.add(1));
            return;
        }
        let n = end.offset_from(begin) as usize;
        let max = isize::MAX as usize / 8;
        if n == max {
            crate::sort_descriptor::throw_length_error(b"vector::_M_realloc_insert\0");
        }
        let len = (n + n.max(1)).min(max);
        let nb = operator_new(len * 8) as *mut *mut u8;
        *nb.add(n) = x;
        if n > 0 {
            core::ptr::copy_nonoverlapping(begin, nb, n);
        }
        if !begin.is_null() {
            operator_delete(begin as *mut u8, cap as usize - begin as usize);
        }
        wr(v, 0, nb);
        wr(v, 8, nb.add(n + 1));
        wr(v, 16, nb.add(len));
    }
}

/// `std::vector<T*>::~vector()` (unwind cleanup in constructors).
///
/// # Safety
///
/// `v` points to a live `std::vector` of node pointers, not used again.
unsafe fn ptrvec_free(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let begin: *mut u8 = rd(v, 0);
        if !begin.is_null() {
            operator_delete(begin, rd::<usize>(v, 16) - begin as usize);
        }
    }
}

/// The address point of a vtable symbol (past offset-to-top and RTTI).
fn tv(t: &u8) -> *const u8 {
    (t as *const u8).wrapping_add(16)
}

/// Runs `f` on a freshly allocated node of `size` bytes; the storage is
/// freed if `f` throws, then the node goes into the store.
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`, and `f` builds a node of `size`
/// bytes in the storage it is given.
unsafe fn create(drv: *mut u8, size: usize, f: impl FnOnce(*mut u8)) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(size);
        f(g.0);
        let p = g.done();
        store_push(drv, p);
        p
    }
}

/// A `vector<ExpressionNode*>`/`vector<QueryNode*>` member with two
/// `emplace_back`s; the vector is freed and the base destroyed if the
/// second one throws.
///
/// # Safety
///
/// `p` points to a node whose base is built (`base_d2` destroys it), with an
/// empty child vector at `off`; `a` and `b` are live nodes.
unsafe fn two_children(p: *mut u8, off: usize, a: *mut u8, b: *mut u8, base_d2: unsafe extern "C" fn(*mut u8)) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        struct G(*mut u8, usize, unsafe extern "C" fn(*mut u8));
        impl Drop for G {
            fn drop(&mut self) {
                // SAFETY: the guard is made once the base is built; the vector at `off` is its child list.
                unsafe {
                    ptrvec_free(self.0.add(self.1));
                    (self.2)(self.0);
                }
            }
        }
        let g = G(p, off, base_d2);
        ptrvec_push(p.add(off), a);
        ptrvec_push(p.add(off), b);
        core::mem::forget(g);
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver`, `l` points to a live node and `r`
/// points to a live node.
unsafe fn create_logical(drv: *mut u8, vt: &u8, l: *mut u8, r: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, LOGICAL_NODE_SIZE, |p| {
            wr(p, 0, tv(vt));
            core::ptr::write_bytes(p.add(8), 0, 0x18);
            two_children(p, 8, l, r, crate::parser::driver::nodes::query_node_d2);
            wr(p, 0, tv(vt));
        })
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver`, `l` points to a live node and `r`
/// points to a live node.
unsafe fn create_compare(drv: *mut u8, vt: &u8, l: *mut u8, op: u8, r: *mut u8, case: bool) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, COMPARE_NODE_SIZE, |p| {
            wr(p, 0, tv(vt));
            core::ptr::write_bytes(p.add(8), 0, 0x18);
            wr::<u8>(p, 0x20, op);
            if case {
                wr::<u8>(p, 0x21, 1);
            }
            two_children(p, 8, l, r, crate::parser::driver::nodes::query_node_d2);
        })
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver` and `q` points to a live `QueryNode`.
unsafe fn create_not(drv: *mut u8, q: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, NOT_NODE_SIZE, |p| {
            wr(p, 0, tv(&NOT_NODE_TV));
            wr(p, 8, q);
        })
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver`, `prop` points to a live
/// `PropertyNode` and `limits` points to a live `ListNode`.
unsafe fn create_between(drv: *mut u8, prop: *mut u8, limits: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, BETWEEN_NODE_SIZE, |p| {
            wr(p, 0, tv(&BETWEEN_NODE_TV));
            wr(p, 8, prop);
            wr(p, 0x10, limits);
        })
    }
}

/// `GeoWithinNode(PropertyNode*, GeospatialNode*)`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`, `prop` points to a live
/// `PropertyNode` and `geo` points to a live `GeospatialNode`.
unsafe fn create_geo_within(drv: *mut u8, prop: *mut u8, geo: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, GEO_WITHIN_NODE_SIZE, |p| {
            wr(p, 0, tv(&GEO_WITHIN_NODE_TV));
            std_string_from_bytes(p.add(0x18), b"");
            wr(p, 8, prop);
            wr(p, 0x10, geo);
        })
    }
}

/// `GeoWithinNode(PropertyNode*, std::string arg)` (by value)
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`, `prop` points to a live
/// `PropertyNode` and `arg` points to a live `std::string`.
unsafe fn create_geo_within_arg(drv: *mut u8, prop: *mut u8, arg: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, GEO_WITHIN_NODE_SIZE, |p| {
            let mut param = StrGuard::new();
            std_string_from_bytes(param.p(), s_bytes(arg));
            param.arm();
            wr(p, 0, tv(&GEO_WITHIN_NODE_TV));
            wr::<usize>(p, 0x10, 0);
            std_string_from_bytes(p.add(0x18), b"");
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once the base and its string are built.
                    unsafe {
                        std_string_dispose(self.0.add(0x18));
                        crate::parser::driver::nodes::query_node_d2(self.0);
                    }
                }
            }
            let g = G(p);
            wr(p, 8, prop);
            s_copy_assign(p.add(0x18), s_bytes(param.p()));
            core::mem::forget(g);
            param.destroy();
        })
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver`, `l` points to a live node and `r`
/// points to a live node.
unsafe fn create_operation(drv: *mut u8, l: *mut u8, op: u8, r: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, OPERATION_NODE_SIZE, |p| {
            wr(p, 0, tv(&OPERATION_NODE_TV));
            wr(p, 8, l);
            wr(p, 0x10, r);
            wr::<u8>(p, 0x18, op);
        })
    }
}

/// `PathNode::finish()`
///
/// # Safety
///
/// `path` points to a live `PathNode`.
unsafe fn path_finish(path: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<i32>(path, PN_BACKLINK) != 0 {
            // path_elems.push_back(backlink_str): a temporary PathElement, moved in
            let mut tmp = PeTemp::uninit();
            tmp.set_string(s_bytes(path.add(PN_BACKLINK_STR)));
            path_push(path.add(PN_ELEMS), |e| pe_move(e, tmp.p()));
            tmp.destroy();
        }
    }
}

/// `PropertyNode(PathNode* path, util::Optional<ExpressionComparisonType> ct)`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `path` points to a live
/// `PathNode`.
unsafe fn create_property(drv: *mut u8, path: *mut u8, comp: Option<u8>) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, PROPERTY_NODE_SIZE, |p| {
            wr(p, 0, tv(&PROPERTY_NODE_TV));
            match comp {
                Some(c) => {
                    wr::<u8>(p, 0x10, c);
                    wr::<u8>(p, 0x11, 1);
                }
                None => wr::<u8>(p, 0x11, 0),
            }
            wr::<usize>(p, 0x18, 0);
            core::ptr::write_bytes(p.add(0x20), 0, 0x18); // m_link_chain.m_link_cols
            wr::<usize>(p, 0x38, 0);
            wr::<usize>(p, 0x40, 0);
            wr::<usize>(p, 0x48, 0);
            wr::<usize>(p, 0x50, 0);
            wr::<u8>(p, 0x59, 0);
            std_string_from_bytes(p.add(0x60), b"");
            wr(p, 8, path);
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once the base, the vector and the string are built.
                    unsafe {
                        std_string_dispose(self.0.add(0x60));
                        ptrvec_free(self.0.add(0x20));
                        parser_node_d2(self.0);
                    }
                }
            }
            let g = G(p);
            path_finish(path);
            core::mem::forget(g);
        })
    }
}

/// `LinkAggrNode(PropertyNode*, int, std::string id)` (id by value)
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`, `prop` points to a live
/// `PropertyNode` and `id` points to a live `std::string`.
unsafe fn create_link_aggr(drv: *mut u8, prop: *mut u8, t: i32, id: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, LINK_AGGR_NODE_SIZE, |p| {
            let mut param = StrGuard::new();
            std_string_from_bytes(param.p(), s_bytes(id));
            param.arm();
            wr(p, 0, tv(&LINK_AGGR_NODE_TV));
            wr(p, 8, prop);
            wr::<i32>(p, 0x10, t);
            std_string_from_bytes(p.add(0x18), s_bytes(param.p()));
            param.destroy();
        })
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver` and `prop` points to a live
/// `PropertyNode`.
unsafe fn create_list_aggr(drv: *mut u8, prop: *mut u8, t: i32) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, LIST_AGGR_NODE_SIZE, |p| {
            wr(p, 0, tv(&LIST_AGGR_NODE_TV));
            wr(p, 8, prop);
            wr::<i32>(p, 0x10, t);
        })
    }
}

/// `SubqueryNode(PropertyNode*, std::string var_name, QueryNode*)`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`, `prop` points to a live
/// `PropertyNode`, `var` points to a live `std::string` and `q` points to a
/// live `QueryNode`.
unsafe fn create_subquery(drv: *mut u8, prop: *mut u8, var: *const u8, q: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, SUBQUERY_NODE_SIZE, |p| {
            let mut param = StrGuard::new();
            std_string_from_bytes(param.p(), s_bytes(var));
            param.arm();
            wr(p, 0, tv(&SUBQUERY_NODE_TV));
            wr(p, 8, prop);
            std_string_from_bytes(p.add(0x10), s_bytes(param.p()));
            wr(p, 0x30, q);
            param.destroy();
        })
    }
}

/// `create<GeospatialNode>(...)`: the constructor is out of line (driver.o).
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`, and `ctor` builds a
/// `GeospatialNode` in the storage it is given.
unsafe fn create_geospatial(drv: *mut u8, ctor: impl FnOnce(*mut u8)) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, GEOSPATIAL_NODE_SIZE, ctor)
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver`.
unsafe fn create_descriptor_ordering(drv: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, DESCRIPTOR_ORDERING_NODE_SIZE, |p| {
            wr(p, 0, tv(&DESCRIPTOR_ORDERING_NODE_TV));
            core::ptr::write_bytes(p.add(8), 0, 0x18);
        })
    }
}

/// `DescriptorNode(Type t)` / `DescriptorNode(Type t, const std::string& str)`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `limit_str` points to a live
/// `std::string`.
unsafe fn create_descriptor(drv: *mut u8, t: i32, limit_str: Option<*const u8>) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, DESCRIPTOR_NODE_SIZE, |p| {
            wr(p, 0, tv(&DESCRIPTOR_NODE_TV));
            core::ptr::write_bytes(p.add(8), 0, 0x18 + 0x28);
            wr::<i64>(p, 0x48, -1);
            wr::<i32>(p, 0x50, t);
            if let Some(s) = limit_str {
                wr::<i64>(p, 0x48, strtol(s_ptr(s), null_mut(), 0));
            }
        })
    }
}

/// `DescriptorNode::add(PathNode* path)`: `columns.emplace_back()` (a Path),
/// then `vec = std::move(path->path_elems)`.
///
/// # Safety
///
/// `d` points to a live `DescriptorNode` and `path` points to a live
/// `PathNode`.
unsafe fn descriptor_add(d: *mut u8, path: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        const V: usize = 0x18;
        let v = d.add(8);
        let begin: *mut u8 = rd(v, 0);
        let end: *mut u8 = rd(v, 8);
        let cap: *mut u8 = rd(v, 16);
        let slot;
        if end != cap {
            core::ptr::write_bytes(end, 0, V);
            wr(v, 8, end.add(V));
            slot = end;
        } else {
            let n = (end as usize - begin as usize) / V;
            let max = isize::MAX as usize / V;
            if n == max {
                crate::sort_descriptor::throw_length_error(b"vector::_M_realloc_insert\0");
            }
            let len = (n + n.max(1)).min(max);
            let nb = operator_new(len * V);
            core::ptr::write_bytes(nb.add(n * V), 0, V);
            // vector<PathElement> moves (noexcept): the three pointers
            if n > 0 {
                core::ptr::copy_nonoverlapping(begin, nb, n * V);
            }
            if !begin.is_null() {
                operator_delete(begin, cap as usize - begin as usize);
            }
            wr(v, 0, nb);
            wr(v, 8, nb.add((n + 1) * V));
            wr(v, 16, nb.add(len * V));
            slot = nb.add(n * V);
        }
        // vec = std::move(path->path_elems): vec is empty, so nothing is freed
        let src = path.add(PN_ELEMS);
        let old: [usize; 3] = rd(slot, 0);
        core::ptr::copy_nonoverlapping(src, slot, V);
        core::ptr::write_bytes(src, 0, V);
        if old[0] != 0 {
            path_dispose_raw(old);
        }
    }
}

/// `DescriptorNode::add(PathNode* path, bool direction)`
///
/// # Safety
///
/// `d` points to a live `DescriptorNode` and `path` points to a live
/// `PathNode`.
unsafe fn descriptor_add_dir(d: *mut u8, path: *mut u8, dir: bool) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        descriptor_add(d, path);
        crate::sort_descriptor::bv_push_back(d.add(0x20), dir);
    }
}

/// `ConstantNode(Type t, const std::string& str)` or, with `comp`,
/// `ConstantNode(ExpressionComparisonType, const std::string&)`.
///
/// # Safety
///
/// `p` points to storage of the kind the name gives.
unsafe fn constant_init(p: *mut u8, t: i32, text: &[u8], comp: Option<u8>) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(p, 0, tv(&CONSTANT_NODE_TV));
        wr::<i32>(p, 8, t);
        std_string_from_bytes(p.add(0x10), text);
        std_string_from_bytes(p.add(0x30), b"");
        match comp {
            Some(c) => {
                wr::<u8>(p, 0x50, c);
                wr::<u8>(p, 0x51, 1);
            }
            None => wr::<u8>(p, 0x51, 0),
        }
        wr::<u8>(p, 0x78, 0); // m_target_table: disengaged
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver` and `text` points to a live
/// `std::string`.
unsafe fn create_constant(drv: *mut u8, t: i32, text: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, CONSTANT_NODE_SIZE, |p| constant_init(p, t, s_bytes(text), None))
    }
}

/// `create<ConstantNode>(type, "")`: the literal becomes a temporary string.
///
/// # Safety
///
/// `drv` points to a live `ParserDriver`.
unsafe fn create_constant_empty(drv: *mut u8, t: i32) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, CONSTANT_NODE_SIZE, |p| constant_init(p, t, b"", None))
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver` and `text` points to a live
/// `std::string`.
unsafe fn create_constant_arg(drv: *mut u8, comp: u8, text: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, CONSTANT_NODE_SIZE, |p| constant_init(p, CT_ARG, s_bytes(text), Some(comp)))
    }
}

/// `ConstantNode::add_table(std::string table_name)`:
/// `m_target_table = table_name.substr(1, table_name.size() - 2)`.
///
/// # Safety
///
/// `c` points to a live `ConstantNode` and `name` points to a live
/// `std::string`.
unsafe fn constant_add_table(c: *mut u8, name: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut param = StrGuard::new();
        std_string_from_bytes(param.p(), s_bytes(name));
        param.arm();
        let b = s_bytes(param.p());
        if b.is_empty() {
            substr_out_of_range();
        }
        let n = core::cmp::min(b.len().wrapping_sub(2), b.len() - 1);
        let mut sub = StrGuard::new();
        std_string_from_bytes(sub.p(), &b[1..1 + n]);
        sub.arm();
        let opt = c.add(0x58);
        if rd::<u8>(opt, 0x20) != 0 {
            crate::serializer::s_move_assign(opt, sub.p());
        } else {
            s_move_construct(opt, sub.p());
            wr::<u8>(opt, 0x20, 1);
        }
        sub.destroy();
        param.destroy();
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver` and `elem` points to a live
/// `PathElement`.
unsafe fn create_list(drv: *mut u8, elem: Option<*mut u8>) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, LIST_NODE_SIZE, |p| {
            wr(p, 0, tv(&LIST_NODE_TV));
            core::ptr::write_bytes(p.add(8), 0, 0x18);
            wr::<u8>(p, 0x21, 0);
            if let Some(e) = elem {
                struct G(*mut u8);
                impl Drop for G {
                    fn drop(&mut self) {
                        // SAFETY: the guard is made once the base and its vector are built.
                        unsafe {
                            ptrvec_free(self.0.add(8));
                            parser_node_d2(self.0);
                        }
                    }
                }
                let g = G(p);
                ptrvec_push(p.add(8), e);
                core::mem::forget(g);
            }
        })
    }
}

/// # Safety
///
/// `drv` points to a live `ParserDriver`.
unsafe fn create_true_or_false(drv: *mut u8, v: bool) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, TRUE_OR_FALSE_NODE_SIZE, |p| {
            wr(p, 0, tv(&TRUE_OR_FALSE_NODE_TV));
            wr::<u8>(p, 8, v as u8);
        })
    }
}

/// `PostOpNode(std::string op_literal, OpType type)` (the literal by value)
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `lit` points to a live
/// `std::string`.
unsafe fn create_post_op(drv: *mut u8, lit: *const u8, t: i32) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, POST_OP_NODE_SIZE, |p| {
            let mut param = StrGuard::new();
            std_string_from_bytes(param.p(), s_bytes(lit));
            param.arm();
            wr(p, 0, tv(&POST_OP_NODE_TV));
            wr::<i32>(p, 8, t);
            std_string_from_bytes(p.add(0x10), s_bytes(param.p()));
            param.destroy();
        })
    }
}

/// The members of a `PathNode` before its constructor body.
///
/// # Safety
///
/// `p` points to storage of the kind the name gives.
unsafe fn path_node_members(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(p, 0, tv(&PATH_NODE_TV));
        core::ptr::write_bytes(p.add(PN_ELEMS), 0, 0x18);
        wr::<usize>(p, PN_CURRENT, 0);
    }
}

/// `PathNode(const PathElement& first)` from a `std::string` (the temporary
/// `PathElement` is built after the node's storage, destroyed after the
/// node is constructed).
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `id` points to a live
/// `std::string`.
unsafe fn create_path(drv: *mut u8, id: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = NewGuard::new(PATH_NODE_SIZE);
        let p = g.0;
        let mut first = PeTemp::uninit();
        first.set_string(s_bytes(id));
        path_node_members(p);
        std_string_from_bytes(p.add(PN_ARG), b"");
        std_string_from_bytes(p.add(PN_BACKLINK_STR), b"");
        wr::<i32>(p, PN_BACKLINK, 0);
        {
            struct G(*mut u8);
            impl Drop for G {
                fn drop(&mut self) {
                    // SAFETY: the guard is made once the members are built.
                    unsafe { path_node_destroy_members(self.0) }
                }
            }
            let gg = G(p);
            path_add_element(p, first.p());
            core::mem::forget(gg);
        }
        let p = g.done();
        first.destroy();
        store_push(drv, p);
        p
    }
}

/// `PathNode(const std::string& arg_str, ArgTag)`
///
/// # Safety
///
/// `drv` points to a live `ParserDriver` and `arg` points to a live
/// `std::string`.
unsafe fn create_path_arg(drv: *mut u8, arg: *const u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        create(drv, PATH_NODE_SIZE, |p| {
            path_node_members(p);
            std_string_from_bytes(p.add(PN_ARG), s_bytes(arg));
            std_string_from_bytes(p.add(PN_BACKLINK_STR), b"");
            wr::<i32>(p, PN_BACKLINK, 0);
        })
    }
}

/// # Safety
///
/// `p` points to storage of the kind the name gives.
unsafe fn path_node_destroy_members(p: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        std_string_dispose(p.add(PN_BACKLINK_STR));
        std_string_dispose(p.add(PN_ARG));
        path_dispose(p.add(PN_ELEMS));
        parser_node_d2(p);
    }
}

/// `PathNode::~PathNode()` (base object)
///
/// # Safety
///
/// `this` points to a live `PathNode`.
#[export_name = "_ZN5realm12query_parser8PathNodeD2Ev"]
pub unsafe extern "C" fn path_node_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, tv(&PATH_NODE_TV));
        path_node_destroy_members(this);
    }
}
/// # Safety
///
/// `this` points to a live `PathNode`.
#[export_name = "_ZN5realm12query_parser8PathNodeD1Ev"]
pub unsafe extern "C" fn path_node_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        path_node_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live `PathNode`.
#[export_name = "_ZN5realm12query_parser8PathNodeD0Ev"]
pub unsafe extern "C" fn path_node_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        path_node_d2(this);
        operator_delete(this, PATH_NODE_SIZE);
    }
}

/// `PostOpNode::~PostOpNode()` (base object)
///
/// # Safety
///
/// `this` points to a live `PostOpNode`.
#[export_name = "_ZN5realm12query_parser10PostOpNodeD2Ev"]
pub unsafe extern "C" fn post_op_node_d2(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        wr(this, 0, tv(&POST_OP_NODE_TV));
        std_string_dispose(this.add(0x10));
        parser_node_d2(this);
    }
}
/// # Safety
///
/// `this` points to a live `PostOpNode`.
#[export_name = "_ZN5realm12query_parser10PostOpNodeD1Ev"]
pub unsafe extern "C" fn post_op_node_d1(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        post_op_node_d2(this)
    }
}
/// # Safety
///
/// `this` points to a live `PostOpNode`.
#[export_name = "_ZN5realm12query_parser10PostOpNodeD0Ev"]
pub unsafe extern "C" fn post_op_node_d0(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        post_op_node_d2(this);
        operator_delete(this, POST_OP_NODE_SIZE);
    }
}

// --- PathElement and Path ----------------------------------------------------

/// A temporary `PathElement` (destroyed on unwind).
pub(crate) struct PeTemp {
    buf: [u64; PE_SIZE / 8],
    live: bool,
}
impl PeTemp {
    /// Makes an empty temporary a key (`PathElement(std::string)`), in
    /// place: an SSO string points into its own buffer, so the temporary
    /// must not move afterwards.
    ///
    /// # Safety
    ///
    /// The temporary is empty, and is not moved once this returns.
    pub(crate) unsafe fn set_string(&mut self, s: &[u8]) {
        // SAFETY: the method's contract (see `# Safety`).
        unsafe {
            std_string_from_bytes(self.p(), s);
            wr::<i32>(self.p(), PE_TYPE, PE_KEY);
            self.live = true;
        }
    }
    pub(crate) fn from_int(v: i64, ty: i32) -> Self {
        let mut t = PeTemp { buf: [0; PE_SIZE / 8], live: true };
        // SAFETY: the element's payload and type fields lie inside the buffer.
        unsafe {
            wr::<i64>(t.p(), 0, v);
            wr::<i32>(t.p(), PE_TYPE, ty);
        }
        t
    }
    /// Storage for a `PathElement` returned by value (sret).
    pub(crate) fn uninit() -> Self {
        PeTemp { buf: [0; PE_SIZE / 8], live: false }
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    pub(crate) fn destroy(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: `live` means the buffer holds a built element.
            unsafe { pe_destroy(self.p()) }
        }
    }
}
impl Drop for PeTemp {
    fn drop(&mut self) {
        self.destroy()
    }
}

/// # Safety
///
/// `e` points to a live `syntax_error`.
pub(crate) unsafe fn pe_destroy(e: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if rd::<i32>(e, PE_TYPE) == PE_KEY {
            std_string_dispose(e);
        }
    }
}
/// `PathElement(const PathElement&)` into raw storage.
///
/// # Safety
///
/// `e` points to a live `syntax_error` and `src` points to a live element.
pub(crate) unsafe fn pe_copy(e: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t: i32 = rd(src, PE_TYPE);
        // The string first: if it throws, `e` keeps its old (non-key) type, so
        // pe_assign's destination never claims a string it does not hold.
        if t == PE_KEY {
            std_string_from_bytes(e, s_bytes(src));
        } else {
            wr::<i64>(e, 0, rd(src, 0));
        }
        wr::<i32>(e, PE_TYPE, t);
    }
}
/// `PathElement(PathElement&&)` into raw storage.
///
/// # Safety
///
/// `e` points to a live `syntax_error` and `src` points to a live element.
pub(crate) unsafe fn pe_move(e: *mut u8, src: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let t: i32 = rd(src, PE_TYPE);
        wr::<i32>(e, PE_TYPE, t);
        if t == PE_KEY {
            s_move_construct(e, src);
        } else {
            wr::<i64>(e, 0, rd(src, 0));
        }
    }
}

/// `path.push_back(...)` on a `std::vector<PathElement>`: `make` builds the
/// new element; a full vector is reallocated (`_M_realloc_insert`: the new
/// element first, then the old ones moved and destroyed).
///
/// # Safety
///
/// `v` points to a live `std::vector<PathElement>`, and `make` builds an
/// element in the storage it is given.
pub(crate) unsafe fn path_push(v: *mut u8, make: impl FnOnce(*mut u8)) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let begin: *mut u8 = rd(v, 0);
        let end: *mut u8 = rd(v, 8);
        let cap: *mut u8 = rd(v, 16);
        if end != cap {
            make(end);
            wr(v, 8, end.add(PE_SIZE));
            return;
        }
        let n = (end as usize - begin as usize) / PE_SIZE;
        let max = isize::MAX as usize / PE_SIZE;
        if n == max {
            crate::sort_descriptor::throw_length_error(b"vector::_M_realloc_insert\0");
        }
        let len = (n + n.max(1)).min(max);
        let g = NewGuard::new(len * PE_SIZE);
        let nb = g.0;
        make(nb.add(n * PE_SIZE));
        let nb = g.done();
        for i in 0..n {
            pe_move(nb.add(i * PE_SIZE), begin.add(i * PE_SIZE));
            pe_destroy(begin.add(i * PE_SIZE));
        }
        if !begin.is_null() {
            operator_delete(begin, cap as usize - begin as usize);
        }
        wr(v, 0, nb);
        wr(v, 8, nb.add((n + 1) * PE_SIZE));
        wr(v, 16, nb.add(len * PE_SIZE));
    }
}

/// `std::vector<PathElement>::~vector()`
///
/// # Safety
///
/// `v` points to a live `std::vector<PathElement>`, not used again.
pub(crate) unsafe fn path_dispose(v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        path_dispose_raw(rd(v, 0));
    }
}
/// Destroys the elements of `{begin, end, capacity}` and frees its buffer.
///
/// # Safety
///
/// `v` is the `{begin, end, capacity}` of a `std::vector<PathElement>` that
/// is not used again.
unsafe fn path_dispose_raw(v: [usize; 3]) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let begin = v[0] as *mut u8;
        let end = v[1] as *mut u8;
        let mut e = begin;
        while e != end {
            pe_destroy(e);
            e = e.add(PE_SIZE);
        }
        if !begin.is_null() {
            operator_delete(begin, v[2] - v[0]);
        }
    }
}

/// `PathNode::add_element(const PathElement& elem)`
///
/// # Safety
///
/// `path` points to a live `PathNode` and `elem` points to a live
/// `PathElement`.
pub(crate) unsafe fn path_add_element(path: *mut u8, elem: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let is_key = rd::<i32>(elem, PE_TYPE) == PE_KEY;
        let backlink: i32 = rd(path, PN_BACKLINK);
        if backlink != 0 {
            if !is_key {
                throw_syntax_error(b"An ID must follow @links");
            }
            // backlink_str += "." + elem.get_key();
            let key = s_bytes(elem);
            let mut tmp = StrGuard::new();
            std_string_from_bytes(tmp.p(), b"");
            tmp.arm();
            string_reserve(tmp.p(), 1 + key.len());
            s_append(tmp.p(), b".");
            s_append(tmp.p(), key);
            s_append(path.add(PN_BACKLINK_STR), s_bytes(tmp.p()));
            tmp.destroy();
            if backlink == 2 {
                let mut pe = PeTemp::uninit();
                pe.set_string(s_bytes(path.add(PN_BACKLINK_STR)));
                path_push(path.add(PN_ELEMS), |e| pe_move(e, pe.p()));
                pe.destroy();
                wr::<i32>(path, PN_BACKLINK, 0);
            } else {
                wr::<i32>(path, PN_BACKLINK, backlink + 1);
            }
        } else if is_key && s_bytes(elem) == b"@links" {
            wr::<i32>(path, PN_BACKLINK, 1);
            s_assign(path.add(PN_BACKLINK_STR), b"@links");
        } else {
            path_push(path.add(PN_ELEMS), |e| pe_copy(e, elem));
        }
    }
}

// --- parse -------------------------------------------------------------------

try_catch_with_syntax_error!();
macro_rules! try_catch_with_syntax_error {
    () => {
        crate::cxx::try_catch_with!(realm_rs_bison_catch_syntax_error, "_ZTIN2yy6parser12syntax_errorE");
    };
}
use try_catch_with_syntax_error;

extern "C-unwind" {
    fn realm_rs_bison_catch_syntax_error(
        f: unsafe extern "C-unwind" fn(*mut u8),
        h: unsafe extern "C-unwind" fn(*mut u8, *mut u8),
        d: *mut u8,
    ) -> bool;
}

/// `try { f(); } catch (const syntax_error& e) { YYCDEBUG ...; error(e); }`:
/// true if caught.
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
unsafe fn catch_syntax_error<F: FnOnce()>(this: *mut u8, f: F) -> bool {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        struct Data<F> {
            f: Option<F>,
            this: *mut u8,
        }
        /// The `try` body.
        ///
        /// # Safety
        ///
        /// `d` points to the `Data<F>` that `catch_syntax_error` passes.
        unsafe extern "C-unwind" fn body<F: FnOnce()>(d: *mut u8) {
            // SAFETY: the caller's contract.
            let d = unsafe { &mut *(d as *mut Data<F>) };
            (d.f.take().unwrap())()
        }
        /// The `catch (const syntax_error& e)` handler.
        ///
        /// # Safety
        ///
        /// `d` is as for `body`, and `e` points to the caught `syntax_error`.
        unsafe extern "C-unwind" fn handler<F: FnOnce()>(d: *mut u8, e: *mut u8) {
            // SAFETY: the caller's contract; `what()` is vtable slot 2 and
            // returns a C string.
            unsafe {
                let d = &mut *(d as *mut Data<F>);
                if rd::<i32>(d.this, P_DEBUG) != 0 {
                    let os: *mut u8 = rd(d.this, P_CDEBUG);
                    let o = ostream_cstr(os, c"Caught exception: ".as_ptr());
                    let what: unsafe extern "C-unwind" fn(*const u8) -> *const c_char = vslot(e, 2);
                    let o = ostream_cstr(o, what(e));
                    ostream_char(o, b'\n' as u32);
                }
                error_syntax_error(d.this, e);
            }
        }
        let mut d = Data { f: Some(f), this };
        realm_rs_bison_catch_syntax_error(body::<F>, handler::<F>, (&raw mut d).cast())
    }
}

/// The cleanup of `catch (...)` in `parse()`: the lookahead and the stack
/// (down to one symbol) are destroyed before the exception goes on.
struct ParseCleanup {
    this: *mut u8,
    la: *mut u8,
    armed: bool,
}
impl Drop for ParseCleanup {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: armed means the parse is unwinding with the lookahead and stack built.
            unsafe {
                cdebug(self.this, c"Exception caught: cleaning lookahead and stack\n");
                if rd::<i32>(self.la, SYM_KIND) != SYM_YYEMPTY {
                    // yy_destroy_(YY_NULLPTR, yyla): nothing printed
                }
                while 1 < st_size(self.this) {
                    st_pop(self.this, 1);
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Label {
    NewState,
    Backup,
    Default,
    Reduce,
    ErrLab,
    ErrorLab,
    ErrLab1,
    Accept,
    Abort,
}

/// `parser::parse()`
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[export_name = "_ZN2yy6parser5parseEv"]
pub unsafe extern "C-unwind" fn parse(this: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut yyn: i32 = 0;
        let mut yylen: i32 = 0;
        let mut yyerrstatus: i32 = 0;
        let mut yyla = Lookahead::new();
        let mut cleanup = ParseCleanup { this, la: yyla.p(), armed: true };

        cdebug(this, c"Starting parse\n");
        st_clear(this);
        yypush_sym(this, core::ptr::null(), 0, yyla.p());

        let mut label = Label::NewState;
        let result = loop {
            match label {
                Label::NewState => {
                    if rd::<i32>(this, P_DEBUG) != 0 {
                        let os: *mut u8 = rd(this, P_CDEBUG);
                        let o = ostream_cstr(os, c"Entering state ".as_ptr());
                        let o = ostream_int(o, rd::<u8>(st_at(this, 0), SS_STATE) as i32);
                        ostream_char(o, b'\n' as u32);
                    }
                    stack_print(this);
                    if rd::<u8>(st_at(this, 0), SS_STATE) as i32 == YYFINAL {
                        label = Label::Accept;
                        continue;
                    }
                    label = Label::Backup;
                }
                Label::Backup => {
                    yyn = YYPACT[rd::<u8>(st_at(this, 0), SS_STATE) as usize] as i32;
                    if yy_pact_value_is_default_(yyn) {
                        label = Label::Default;
                        continue;
                    }
                    if rd::<i32>(yyla.p(), SYM_KIND) == SYM_YYEMPTY {
                        cdebug(this, c"Reading a token\n");
                        let la = yyla.p();
                        let scanner: *mut u8 = rd(this, P_SCANNER);
                        let caught = catch_syntax_error(this, || {
                            let mut look = Lookahead::new();
                            yylex(look.p(), scanner);
                            // yyla.move(yylookahead)
                            let k: i32 = rd(look.p(), SYM_KIND);
                            wr::<i32>(la, SYM_KIND, k);
                            val_move(la.add(VAL), look.p().add(VAL), kind_vt(k));
                            wr::<i32>(look.p(), SYM_KIND, SYM_YYEMPTY);
                        });
                        if caught {
                            label = Label::ErrLab1;
                            continue;
                        }
                    }
                    symbol_print(this, c"Next token is".as_ptr(), yyla.p(), false);
                    if rd::<i32>(yyla.p(), SYM_KIND) == SYM_YYERROR {
                        wr::<i32>(yyla.p(), SYM_KIND, SYM_YYUNDEF);
                        label = Label::ErrLab1;
                        continue;
                    }
                    yyn += rd::<i32>(yyla.p(), SYM_KIND);
                    if yyn < 0 || YYLAST < yyn || YYCHECK[yyn as usize] as i32 != rd::<i32>(yyla.p(), SYM_KIND) {
                        label = Label::Default;
                        continue;
                    }
                    yyn = YYTABLE[yyn as usize] as i32;
                    if yyn <= 0 {
                        if yy_table_value_is_error_(yyn) {
                            label = Label::ErrLab;
                            continue;
                        }
                        yyn = -yyn;
                        label = Label::Reduce;
                        continue;
                    }
                    if yyerrstatus != 0 {
                        yyerrstatus -= 1;
                    }
                    yypush_sym(this, c"Shifting".as_ptr(), yyn as u32, yyla.p());
                    label = Label::NewState;
                }
                Label::Default => {
                    yyn = YYDEFACT[rd::<u8>(st_at(this, 0), SS_STATE) as usize] as i32;
                    label = if yyn == 0 { Label::ErrLab } else { Label::Reduce };
                }
                Label::Reduce => {
                    yylen = YYR2[yyn as usize] as i32;
                    let mut yylhs = StackSym::new();
                    let lhs = yylhs.p();
                    wr::<u8>(lhs, SS_STATE, yy_lr_goto_state_(rd::<u8>(st_at(this, yylen as usize), SS_STATE) as u32, YYR1[yyn as usize] as i32) as u8);
                    val_emplace(lhs.add(VAL), kind_vt(YYR1[yyn as usize] as i32));
                    reduce_print(this, yyn);
                    let rule = yyn;
                    let caught = catch_syntax_error(this, || action(this, rule, lhs));
                    if caught {
                        label = Label::ErrorLab;
                        continue;
                    }
                    symbol_print(this, c"-> $$ =".as_ptr(), lhs, true);
                    st_pop(this, yylen as usize);
                    yylen = 0;
                    yypush_ss(this, core::ptr::null(), lhs);
                    label = Label::NewState;
                }
                Label::ErrLab => {
                    if yyerrstatus == 0 {
                        let mut ctx = [0usize; 2];
                        context_c2(ctx.as_mut_ptr().cast(), this, yyla.p());
                        let mut msg = StrGuard::new();
                        let f: unsafe extern "C-unwind" fn(*mut u8, *const u8, *const u8) -> *mut u8 = vslot(this, 4);
                        f(msg.p(), this, ctx.as_ptr().cast());
                        msg.arm();
                        call_error(this, msg.p());
                        msg.destroy();
                    }
                    if yyerrstatus == 3 {
                        let k: i32 = rd(yyla.p(), SYM_KIND);
                        if k == SYM_YYEOF {
                            label = Label::Abort;
                            continue;
                        } else if k != SYM_YYEMPTY {
                            symbol_print(this, c"Error: discarding".as_ptr(), yyla.p(), false);
                            la_clear(yyla.p());
                        }
                    }
                    label = Label::ErrLab1;
                }
                Label::ErrorLab => {
                    st_pop(this, yylen as usize);
                    yylen = 0;
                    stack_print(this);
                    label = Label::ErrLab1;
                }
                Label::ErrLab1 => {
                    yyerrstatus = 3;
                    let mut abort = false;
                    loop {
                        yyn = YYPACT[rd::<u8>(st_at(this, 0), SS_STATE) as usize] as i32;
                        if !yy_pact_value_is_default_(yyn) {
                            yyn += SYM_YYERROR;
                            if 0 <= yyn && yyn <= YYLAST && YYCHECK[yyn as usize] as i32 == SYM_YYERROR {
                                yyn = YYTABLE[yyn as usize] as i32;
                                if 0 < yyn {
                                    break;
                                }
                            }
                        }
                        if st_size(this) == 1 {
                            abort = true;
                            break;
                        }
                        symbol_print(this, c"Error: popping".as_ptr(), st_at(this, 0), true);
                        st_pop(this, 1);
                        stack_print(this);
                    }
                    if abort {
                        label = Label::Abort;
                        continue;
                    }
                    let mut error_token = StackSym::new();
                    wr::<u8>(error_token.p(), SS_STATE, yyn as u8);
                    yypush_ss(this, c"Shifting".as_ptr(), error_token.p());
                    label = Label::NewState;
                }
                Label::Accept => break 0,
                Label::Abort => break 1,
            }
        };

        // yyreturn
        if rd::<i32>(yyla.p(), SYM_KIND) != SYM_YYEMPTY {
            symbol_print(this, c"Cleanup: discarding lookahead".as_ptr(), yyla.p(), false);
        }
        st_pop(this, yylen as usize);
        stack_print(this);
        while 1 < st_size(this) {
            symbol_print(this, c"Cleanup: popping".as_ptr(), st_at(this, 0), true);
            st_pop(this, 1);
        }
        cleanup.armed = false;
        // yyla is destroyed (in place) on return
        result
    }
}

/// `yystack_[i].value.as<T*>()`
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[inline]
unsafe fn sp(this: *const u8, i: usize) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        as_ptr(st_at(this, i))
    }
}
/// `yystack_[i].value.as<std::string>()`
///
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[inline]
unsafe fn ss_str(this: *const u8, i: usize) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        as_str(st_at(this, i))
    }
}
/// # Safety
///
/// `this` points to a live `yy::parser`.
#[inline]
unsafe fn sv<T: Copy>(this: *const u8, i: usize) -> T {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        rd(st_at(this, i), VAL)
    }
}

/// `basic_string::substr(1, n)` on an empty string.
fn substr_out_of_range() -> ! {
    // SAFETY: the format takes a C string and two `size_t`s, as passed.
    unsafe { crate::query_engine::throw_out_of_range_fmt(
        c"%s: __pos (which is %zu) > this->size() (which is %zu)".as_ptr().cast(),
        c"basic_string::substr".as_ptr(),
        1usize,
        0usize,
    ) }
}

/// `std::string::substr(1, size() - 2)` of a quoted literal.
///
/// # Safety
///
/// `dst` points to storage for a `std::string` and `s` points to a live symbol.
unsafe fn unquote_into(dst: *mut u8, s: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = s_bytes(s);
        if b.is_empty() {
            substr_out_of_range();
        }
        let n = core::cmp::min(b.len().wrapping_sub(2), b.len() - 1);
        std_string_from_bytes(dst, &b[1..1 + n]);
    }
}

/// The semantic actions (`switch (yyn)` in `parse()`).
///
/// # Safety
///
/// `this` points to a live `yy::parser` and `lhs` points to a symbol slot of
/// the current rule.
unsafe fn action(this: *mut u8, rule: i32, lhs: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let drv: *mut u8 = rd(this, P_DRV);
        match rule {
            2 => {
                wr(drv, DRV_RESULT, sp(this, 1));
                wr(drv, DRV_ORDERING, sp(this, 0));
            }
            3 | 8 | 18 | 24..=28 | 43 => set_ptr(lhs, sp(this, 0)),
            4 => set_ptr(lhs, create_logical(drv, &OR_NODE_TV, sp(this, 2), sp(this, 0))),
            5 => set_ptr(lhs, create_logical(drv, &AND_NODE_TV, sp(this, 2), sp(this, 0))),
            6 => set_ptr(lhs, create_not(drv, sp(this, 0))),
            7 | 19 | 42 => set_ptr(lhs, sp(this, 1)),
            9 => set_ptr(lhs, create_compare(drv, &EQUALITY_NODE_TV, sp(this, 2), sv(this, 1), sp(this, 0), true)),
            10 => {
                let t = create_compare(drv, &EQUALITY_NODE_TV, sp(this, 3), sv(this, 2), sp(this, 0), true);
                wr::<u8>(t, 0x21, 0);
                set_ptr(lhs, t);
            }
            11 => set_ptr(lhs, create_compare(drv, &RELATIONAL_NODE_TV, sp(this, 2), sv(this, 1), sp(this, 0), false)),
            12 => set_ptr(lhs, create_compare(drv, &STRING_OPS_NODE_TV, sp(this, 2), sv(this, 1), sp(this, 0), true)),
            13 => set_ptr(lhs, create_compare(drv, &STRING_OPS_NODE_TV, sp(this, 2), CMP_TEXT, sp(this, 0), true)),
            14 => {
                let t = create_compare(drv, &STRING_OPS_NODE_TV, sp(this, 3), sv(this, 2), sp(this, 0), true);
                wr::<u8>(t, 0x21, 0);
                set_ptr(lhs, t);
            }
            15 => set_ptr(lhs, create_between(drv, sp(this, 2), sp(this, 0))),
            16 => set_ptr(lhs, create_geo_within(drv, sp(this, 2), sp(this, 0))),
            17 => set_ptr(lhs, create_geo_within_arg(drv, sp(this, 2), ss_str(this, 0))),
            20 => set_ptr(lhs, create_operation(drv, sp(this, 2), b'*', sp(this, 0))),
            21 => set_ptr(lhs, create_operation(drv, sp(this, 2), b'/', sp(this, 0))),
            22 => set_ptr(lhs, create_operation(drv, sp(this, 2), b'+', sp(this, 0))),
            23 => set_ptr(lhs, create_operation(drv, sp(this, 2), b'-', sp(this, 0))),
            29 => {
                let p = create_property(drv, sp(this, 1), None);
                set_ptr(lhs, p);
                wr(p, 0x18, sp(this, 0));
            }
            30 => {
                let p = create_property(drv, sp(this, 1), Some(sv::<i32>(this, 2) as u8));
                set_ptr(lhs, p);
                wr(p, 0x18, sp(this, 0));
            }
            31 => {
                let prop = create_property(drv, sp(this, 3), None);
                set_ptr(lhs, create_link_aggr(drv, prop, sv(this, 2), ss_str(this, 0)));
            }
            32 => {
                let prop = create_property(drv, sp(this, 1), None);
                set_ptr(lhs, create_list_aggr(drv, prop, sv(this, 0)));
            }
            33 => set_ptr(lhs, create_property(drv, sp(this, 0), None)),
            34 => set_ptr(lhs, create_subquery(drv, sp(this, 7), ss_str(this, 5), sp(this, 3))),
            35 => wr::<f64>(lhs, VAL, strtod(s_ptr(ss_str(this, 0)) as *const c_char, null_mut())),
            36 => wr::<f64>(lhs, VAL, strtoll(s_ptr(ss_str(this, 0)) as *const c_char, null_mut(), 0) as f64),
            37 => wr::<f64>(lhs, VAL, get_arg_for_coordinate(drv, ss_str(this, 0))),
            38 => geopoint_assign(lhs, sv(this, 3), sv(this, 1), f64::NAN),
            39 => {
                let alt = strtod(s_ptr(ss_str(this, 1)) as *const c_char, null_mut());
                geopoint_assign(lhs, sv(this, 5), sv(this, 3), alt)
            }
            40 => {
                let gp = st_at(this, 0).add(VAL);
                set_ptr(lhs, create_geospatial(drv, |p| geospatial_node_loop(p, gp)));
            }
            41 => {
                add_point_to_loop(sp(this, 2), st_at(this, 0).add(VAL));
                set_ptr(lhs, sp(this, 2));
            }
            44 => {
                add_loop_to_polygon(sp(this, 2), sp(this, 0));
                set_ptr(lhs, sp(this, 2));
            }
            45 => {
                let p1 = st_at(this, 3).add(VAL);
                let p2 = st_at(this, 1).add(VAL);
                set_ptr(lhs, create_geospatial(drv, |p| geospatial_node_box(p, p1, p2)));
            }
            46 => {
                let gp = st_at(this, 3).add(VAL);
                let r: f64 = sv(this, 1);
                set_ptr(lhs, create_geospatial(drv, |p| geospatial_node_circle(p, gp, r)));
            }
            47 => set_ptr(lhs, sp(this, 1)),
            48 => set_ptr(lhs, create_descriptor_ordering(drv)),
            49..=51 => {
                ptrvec_push(sp(this, 1).add(8), sp(this, 0));
                set_ptr(lhs, sp(this, 1));
            }
            52 | 55 => set_ptr(lhs, sp(this, 1)),
            53 => {
                let d = create_descriptor(drv, 1, None);
                set_ptr(lhs, d);
                descriptor_add(d, sp(this, 0));
            }
            54 => {
                descriptor_add(sp(this, 2), sp(this, 0));
                set_ptr(lhs, sp(this, 2));
            }
            56 => {
                let d = create_descriptor(drv, 0, None);
                set_ptr(lhs, d);
                descriptor_add_dir(d, sp(this, 1), sv::<u8>(this, 0) != 0);
            }
            57 => {
                descriptor_add_dir(sp(this, 3), sp(this, 1), sv::<u8>(this, 0) != 0);
                set_ptr(lhs, sp(this, 3));
            }
            58 => set_ptr(lhs, create_descriptor(drv, 2, Some(ss_str(this, 1)))),
            59 => wr::<u8>(lhs, VAL, 1),
            60 => wr::<u8>(lhs, VAL, 0),
            61 => set_ptr(lhs, sp(this, 1)),
            62 => {
                let l = sp(this, 1);
                wr::<u8>(l, 0x20, sv::<i32>(this, 3) as u8);
                wr::<u8>(l, 0x21, 1);
                set_ptr(lhs, l);
            }
            63 => set_ptr(lhs, create_list(drv, Some(sp(this, 0)))),
            64 => set_ptr(lhs, create_list(drv, None)),
            65 => {
                ptrvec_push(sp(this, 2).add(8), sp(this, 0));
                set_ptr(lhs, sp(this, 2));
            }
            66 => set_ptr(lhs, sp(this, 0)),
            67 => set_ptr(lhs, create_constant(drv, CT_INFINITY, ss_str(this, 0))),
            68 => set_ptr(lhs, create_constant(drv, CT_NAN, ss_str(this, 0))),
            69 => set_ptr(lhs, create_constant(drv, CT_STRING_BASE64, ss_str(this, 0))),
            70 => set_ptr(lhs, create_constant(drv, CT_FLOAT, ss_str(this, 0))),
            71 => set_ptr(lhs, create_constant(drv, CT_TIMESTAMP, ss_str(this, 0))),
            72 => set_ptr(lhs, create_constant(drv, CT_LINK, ss_str(this, 0))),
            73 => set_ptr(lhs, create_constant(drv, CT_TYPED_LINK, ss_str(this, 0))),
            74 => set_ptr(lhs, create_constant_empty(drv, CT_TRUE)),
            75 => set_ptr(lhs, create_constant_empty(drv, CT_FALSE)),
            76 => set_ptr(lhs, create_constant_empty(drv, CT_NULL)),
            77 => set_ptr(lhs, create_constant_arg(drv, sv::<i32>(this, 1) as u8, ss_str(this, 0))),
            78 => {
                let t = sp(this, 1);
                constant_add_table(t, ss_str(this, 3));
                set_ptr(lhs, t);
            }
            79 => set_ptr(lhs, create_constant(drv, CT_BINARY_STR, ss_str(this, 1))),
            80 => set_ptr(lhs, create_constant(drv, CT_BINARY_BASE64, ss_str(this, 1))),
            81 | 82 => set_ptr(lhs, create_constant(drv, CT_NUMBER, ss_str(this, 0))),
            83 => set_ptr(lhs, create_constant(drv, CT_STRING, ss_str(this, 0))),
            84 => set_ptr(lhs, create_constant(drv, CT_UUID, ss_str(this, 0))),
            85 => set_ptr(lhs, create_constant(drv, CT_OID, ss_str(this, 0))),
            86 => set_ptr(lhs, create_constant(drv, CT_ARG, ss_str(this, 0))),
            87 => set_ptr(lhs, create_true_or_false(drv, true)),
            88 => set_ptr(lhs, create_true_or_false(drv, false)),
            89 => wr::<i32>(lhs, VAL, 0),
            90 => wr::<i32>(lhs, VAL, 1),
            91 => wr::<i32>(lhs, VAL, 2),
            92 => set_ptr(lhs, null_mut()),
            93 => set_ptr(lhs, create_post_op(drv, ss_str(this, 0), 0)),
            94 => set_ptr(lhs, create_post_op(drv, ss_str(this, 1), 0)),
            95 => set_ptr(lhs, create_post_op(drv, ss_str(this, 0), 1)),
            96 => wr::<i32>(lhs, VAL, 0),
            97 => wr::<i32>(lhs, VAL, 1),
            98 => wr::<i32>(lhs, VAL, 2),
            99 => wr::<i32>(lhs, VAL, 3),
            100 => wr::<u8>(lhs, VAL, CMP_EQUAL),
            101 => wr::<u8>(lhs, VAL, CMP_NOT_EQUAL),
            102 => wr::<u8>(lhs, VAL, CMP_IN),
            103 => wr::<u8>(lhs, VAL, CMP_LESS),
            104 => wr::<u8>(lhs, VAL, CMP_LESS_EQUAL),
            105 => wr::<u8>(lhs, VAL, CMP_GREATER),
            106 => wr::<u8>(lhs, VAL, CMP_GREATER_EQUAL),
            107 => wr::<u8>(lhs, VAL, CMP_BEGINSWITH),
            108 => wr::<u8>(lhs, VAL, CMP_ENDSWITH),
            109 => wr::<u8>(lhs, VAL, CMP_CONTAINS),
            110 => wr::<u8>(lhs, VAL, CMP_LIKE),
            111 => set_ptr(lhs, create_path(drv, ss_str(this, 0))),
            112 => set_ptr(lhs, create_path_arg(drv, ss_str(this, 0))),
            113 => {
                let mut e = PeTemp::uninit();
                e.set_string(s_bytes(ss_str(this, 0)));
                path_add_element(sp(this, 2), e.p());
                e.destroy();
                set_ptr(lhs, sp(this, 2));
            }
            114 => {
                let n = strtoll(s_ptr(ss_str(this, 1)) as *const c_char, null_mut(), 0);
                let mut e = PeTemp::from_int(n, PE_INDEX);
                path_add_element(sp(this, 3), e.p());
                e.destroy();
                set_ptr(lhs, sp(this, 3));
            }
            115 => {
                let mut e = PeTemp::from_int(0, PE_INDEX);
                path_add_element(sp(this, 3), e.p());
                e.destroy();
                set_ptr(lhs, sp(this, 3));
            }
            116 => {
                let mut e = PeTemp::from_int(-1, PE_INDEX);
                path_add_element(sp(this, 3), e.p());
                e.destroy();
                set_ptr(lhs, sp(this, 3));
            }
            117 => {
                let mut e = PeTemp::from_int(0, PE_ALL);
                path_add_element(sp(this, 3), e.p());
                e.destroy();
                set_ptr(lhs, sp(this, 3));
            }
            118 => {
                let mut sub = StrGuard::new();
                unquote_into(sub.p(), ss_str(this, 1));
                sub.arm();
                let mut e = PeTemp::uninit();
                e.set_string(s_bytes(sub.p()));
                path_add_element(sp(this, 3), e.p());
                e.destroy();
                sub.destroy();
                set_ptr(lhs, sp(this, 3));
            }
            119 => {
                let mut e = PeTemp::uninit();
                get_arg_for_index(e.p(), drv, ss_str(this, 1));
                e.live = true;
                path_add_element(sp(this, 3), e.p());
                e.destroy();
                set_ptr(lhs, sp(this, 3));
            }
            120 | 122..=138 => s_copy_assign_str(as_str(lhs), ss_str(this, 0)),
            121 => {
                let mut t = StrGuard::new();
                std_string_from_bytes(t.p(), b"@links");
                t.arm();
                crate::serializer::s_move_assign(as_str(lhs), t.p());
                t.destroy();
            }
            _ => {}
        }
    }
}

/// `lhs = std::optional<GeoPoint>(GeoPoint{lon, lat[, alt]})`
///
/// # Safety
///
/// `lhs` points to a symbol slot of the current rule.
unsafe fn geopoint_assign(lhs: *mut u8, lon: f64, lat: f64, alt: f64) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let v = lhs.add(VAL);
        wr::<f64>(v, 0, lon);
        wr::<f64>(v, 8, lat);
        wr::<f64>(v, 0x10, alt);
        wr::<u8>(v, 0x18, 1);
    }
}

/// `std::string` copy assignment (`_M_assign`).
///
/// # Safety
///
/// `dst` points to storage for a `std::string` and `src` points to a live
/// element.
unsafe fn s_copy_assign_str(dst: *mut u8, src: *const u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if dst as *const u8 != src {
            s_copy_assign(dst, s_bytes(src));
        }
    }
}
