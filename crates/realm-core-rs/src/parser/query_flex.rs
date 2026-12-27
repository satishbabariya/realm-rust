//! `realm/parser/generated/query_flex.cpp`: the query lexer that flex
//! generates from `query_flex.ll` (reentrant, `noyywrap nounput noinput
//! batch debug never-interactive`), plus `ParserDriver::scan_begin`.
//!
//! The DFA tables and the rule actions come from the generated file through
//! `migration/tools/gen_flex_tables.py` (`flex_tables.rs`). This file is the
//! flex skeleton those tables run on, ported statement by statement; the
//! `goto`s of `yylex` become an explicit step loop.
//!
//! `yylex` returns a `yy::parser::symbol_type` (64 bytes, align 16): symbol
//! kind (`int`) at 0, the semantic value's raw buffer at 0x10 (32 bytes; it
//! holds a `std::string` for every token with a value) and the variant's
//! `yytypeid_` at 0x30. A token without a value value-initializes the
//! buffer (zeroed) and leaves `yytypeid_` null.
//!
//! The scanner's own memory goes through `yyalloc`/`yyrealloc`/`yyfree`
//! (`malloc`/`realloc`/`free`), exactly as upstream.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::flex_tables::*;
use super::keypath_mapping::{string_from_raw, string_move, StrGuard};
use crate::cxx::PendingException;
use core::ffi::{c_char, c_void};
use core::ptr::null_mut;
use crate::parser::driver::check_escapes;
use crate::parser::query_bison::syntax_error_d1;

// --- layouts -----------------------------------------------------------------

/// `struct yy_buffer_state`
#[repr(C)]
pub struct Buf {
    yy_input_file: *mut u8,
    yy_ch_buf: *mut u8,
    yy_buf_pos: *mut u8,
    yy_buf_size: i32,
    yy_n_chars: i32,
    yy_is_our_buffer: i32,
    yy_is_interactive: i32,
    yy_at_bol: i32,
    yy_bs_lineno: i32,
    yy_bs_column: i32,
    yy_fill_buffer: i32,
    yy_buffer_status: i32,
}
const _: () = assert!(core::mem::size_of::<Buf>() == 0x40);

/// `struct yyguts_t`
#[repr(C)]
struct Guts {
    yyextra_r: *mut u8,
    yyin_r: *mut u8,
    yyout_r: *mut u8,
    yy_buffer_stack_top: usize,
    yy_buffer_stack_max: usize,
    yy_buffer_stack: *mut *mut Buf,
    yy_hold_char: u8,
    yy_n_chars: i32,
    yyleng_r: i32,
    yy_c_buf_p: *mut u8,
    yy_init: i32,
    yy_start: i32,
    yy_did_buffer_switch_on_eof: i32,
    yy_start_stack_ptr: i32,
    yy_start_stack_depth: i32,
    yy_start_stack: *mut i32,
    yy_last_accepting_state: i32,
    yy_last_accepting_cpos: *mut u8,
    yylineno_r: i32,
    yy_flex_debug_r: i32,
    yytext_r: *mut u8,
    yy_more_flag: i32,
    yy_more_len: i32,
}
const _: () = {
    assert!(core::mem::size_of::<Guts>() == 0x90);
    assert!(core::mem::offset_of!(Guts, yy_hold_char) == 0x30);
    assert!(core::mem::offset_of!(Guts, yy_c_buf_p) == 0x40);
    assert!(core::mem::offset_of!(Guts, yy_last_accepting_cpos) == 0x70);
    assert!(core::mem::offset_of!(Guts, yy_flex_debug_r) == 0x7c);
    assert!(core::mem::offset_of!(Guts, yytext_r) == 0x80);
};

/// `yy::parser::symbol_type`
const SYM_KIND: usize = 0;
const SYM_VALUE: usize = 0x10;
const SYM_VALUE_SIZE: usize = 32;
const SYM_TYPEID: usize = 0x30;

/// `ParserDriver::parse_buffer` (a `std::string`): data and size.
const DRIVER_PARSE_BUFFER: usize = 0xe8;

const YY_BUF_SIZE: i32 = 16384;
const YY_READ_BUF_SIZE: i32 = 8192;
const YY_BUFFER_NEW: i32 = 0;
const YY_BUFFER_NORMAL: i32 = 1;
const YY_BUFFER_EOF_PENDING: i32 = 2;
const EOB_ACT_CONTINUE_SCAN: i32 = 0;
const EOB_ACT_END_OF_FILE: i32 = 1;
const EOB_ACT_LAST_MATCH: i32 = 2;
const YY_EXIT_FAILURE: i32 = 2;
/// `TOK_END`
const TOK_END: i32 = 0;

// typeinfo for std::string (`yytypeid_` of every string-valued token): weak
// comdat data that only this object defines in the oracle.
core::arch::global_asm!(
    r#"
    .section .rodata._ZTSNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE,"aG",@progbits,_ZTSNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE,comdat
    .weak _ZTSNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE
_ZTSNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE:
    .asciz "NSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"
    .section .data.rel.ro._ZTINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE,"awG",@progbits,_ZTINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE,comdat
    .weak _ZTINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE
    .p2align 3
_ZTINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE:
    .quad _ZTVN10__cxxabiv117__class_type_infoE+16
    .quad _ZTSNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE
    .text
"#,
    options(att_syntax)
);

#[allow(clashing_extern_declarations)]
extern "C" {
    static mut stdin: *mut u8;
    static mut stdout: *mut u8;
    static mut stderr: *mut u8;
    fn malloc(size: usize) -> *mut c_void;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn strlen(s: *const c_char) -> usize;
    fn fprintf(f: *mut u8, fmt: *const c_char, ...) -> i32;
    fn fwrite(p: *const u8, size: usize, n: usize, f: *mut u8) -> usize;
    fn fread(p: *mut u8, size: usize, n: usize, f: *mut u8) -> usize;
    fn getc(f: *mut u8) -> i32;
    fn ferror(f: *mut u8) -> i32;
    fn clearerr(f: *mut u8);
    fn exit(code: i32) -> !;
    fn __errno_location() -> *mut i32;
    #[link_name = "_ZTINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    static STRING_TI: u8;
    #[link_name = "_ZTVN2yy6parser12syntax_errorE"]
    static SYNTAX_ERROR_TV: u8;
    #[link_name = "_ZTIN2yy6parser12syntax_errorE"]
    static SYNTAX_ERROR_TI: u8;
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn runtime_error_c1_string(this: *mut u8, what: *const u8);
}
/// # Safety
///
/// `this` points to a live `syntax_error`, not used again.
unsafe extern "C" fn syntax_error_d1_c(this: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        syntax_error_d1(this)
    }
}

const EINTR: i32 = 4;
const EINVAL: i32 = 22;
const ENOMEM: i32 = 12;
const EOF: i32 = -1;

// --- helpers -----------------------------------------------------------------

/// The scanner, always used through a raw pointer: the helpers it calls
/// change it too.
#[inline]
fn guts(s: *mut u8) -> *mut Guts {
    s as *mut Guts
}

/// `YY_CURRENT_BUFFER`
///
/// # Safety
///
/// `g` points to a live scanner.
#[inline]
unsafe fn current_buffer(g: *mut Guts) -> *mut Buf {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if (*g).yy_buffer_stack.is_null() {
            null_mut()
        } else {
            *(*g).yy_buffer_stack.add((*g).yy_buffer_stack_top)
        }
    }
}
/// `YY_CURRENT_BUFFER_LVALUE`
///
/// # Safety
///
/// `g` points to a live scanner. with a buffer stack.
#[inline]
unsafe fn current_lvalue(g: *mut Guts) -> *mut *mut Buf {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*g).yy_buffer_stack.add((*g).yy_buffer_stack_top)
    }
}

/// `yy_fatal_error(msg)`: print and `exit(2)`.
#[cold]
fn yy_fatal_error(msg: &core::ffi::CStr) -> ! {
    // SAFETY: `%s` takes the C string passed; `stderr` is the C stream.
    unsafe {
        fprintf(stderr, c"%s\n".as_ptr(), msg.as_ptr());
        exit(YY_EXIT_FAILURE)
    }
}

/// The DFA step shared by `yylex`, `yy_get_previous_state` and
/// `yy_try_NUL_trans`: from `state` on equivalence class `c`.
#[inline]
fn dfa_next(mut state: i32, mut c: u8) -> i32 {
    while YY_CHK[(YY_BASE[state as usize] as i32 + c as i32) as usize] as i32 != state {
        state = YY_DEF[state as usize] as i32;
        if state >= YY_META_STATE {
            c = YY_META[c as usize];
        }
    }
    YY_NXT[(YY_BASE[state as usize] as i32 + c as i32) as usize] as i32
}

/// `yytranslate_(t)`
fn yytranslate(t: i32) -> i32 {
    if t <= 0 {
        0
    } else if t <= YY_CODE_MAX {
        YY_TRANSLATE[t as usize] as i32
    } else {
        2
    }
}

/// `symbol_type(token)` for a token without a value.
///
/// # Safety
///
/// `ret` is storage for a `symbol_type`.
unsafe fn sym_empty(ret: *mut u8, tok: i32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *(ret.add(SYM_KIND) as *mut i32) = yytranslate(tok);
        core::ptr::write_bytes(ret.add(SYM_VALUE), 0, SYM_VALUE_SIZE);
        *(ret.add(SYM_TYPEID) as *mut *const u8) = null_mut();
    }
}

/// `symbol_type(token, std::move(v))` for a `std::string` value `v`.
///
/// # Safety
///
/// `ret` is storage for a `symbol_type` and `v` points to a live `std::string`
/// (left empty).
unsafe fn sym_string(ret: *mut u8, tok: i32, v: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        *(ret.add(SYM_KIND) as *mut i32) = yytranslate(tok);
        *(ret.add(SYM_TYPEID) as *mut *const u8) = core::ptr::addr_of!(STRING_TI);
        string_move(ret.add(SYM_VALUE), v);
    }
}

// --- scanner state -----------------------------------------------------------

/// `yy_load_buffer_state()`
///
/// # Safety
///
/// `g` points to a live scanner.
unsafe fn yy_load_buffer_state(g: *mut Guts) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = *current_lvalue(g);
        (*g).yy_n_chars = (*b).yy_n_chars;
        (*g).yy_c_buf_p = (*b).yy_buf_pos;
        (*g).yytext_r = (*g).yy_c_buf_p;
        (*g).yyin_r = (*b).yy_input_file;
        (*g).yy_hold_char = *(*g).yy_c_buf_p;
    }
}

/// `yyensure_buffer_stack()`
///
/// # Safety
///
/// `g` points to a live scanner.
unsafe fn yyensure_buffer_stack(g: *mut Guts) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if (*g).yy_buffer_stack.is_null() {
            let num_to_alloc = 1usize;
            (*g).yy_buffer_stack = yyalloc(num_to_alloc * 8, g as *mut u8) as *mut *mut Buf;
            if (*g).yy_buffer_stack.is_null() {
                yy_fatal_error(c"out of dynamic memory in yyensure_buffer_stack()");
            }
            core::ptr::write_bytes((*g).yy_buffer_stack as *mut u8, 0, num_to_alloc * 8);
            (*g).yy_buffer_stack_max = num_to_alloc;
            (*g).yy_buffer_stack_top = 0;
            return;
        }
        if (*g).yy_buffer_stack_top >= (*g).yy_buffer_stack_max.wrapping_sub(1) {
            let grow_size = 8usize;
            let num_to_alloc = (*g).yy_buffer_stack_max + grow_size;
            (*g).yy_buffer_stack =
                yyrealloc((*g).yy_buffer_stack as *mut u8, num_to_alloc * 8, g as *mut u8) as *mut *mut Buf;
            if (*g).yy_buffer_stack.is_null() {
                yy_fatal_error(c"out of dynamic memory in yyensure_buffer_stack()");
            }
            core::ptr::write_bytes((*g).yy_buffer_stack.add((*g).yy_buffer_stack_max) as *mut u8, 0, grow_size * 8);
            (*g).yy_buffer_stack_max = num_to_alloc;
        }
    }
}

/// `yy_init_buffer(b, file)`: keeps `errno`.
///
/// # Safety
///
/// `b` points to a live buffer of scanner `s`.
unsafe fn yy_init_buffer(b: *mut Buf, file: *mut u8, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let oerrno = *__errno_location();
        yy_flush_buffer(b, s);
        (*b).yy_input_file = file;
        (*b).yy_fill_buffer = 1;
        if b != current_buffer(guts(s)) {
            (*b).yy_bs_lineno = 1;
            (*b).yy_bs_column = 0;
        }
        (*b).yy_is_interactive = 0;
        *__errno_location() = oerrno;
    }
}

/// `yy_get_previous_state()`
///
/// # Safety
///
/// `g` points to a live scanner.
unsafe fn yy_get_previous_state(g: *mut Guts) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut state = (*g).yy_start;
        let mut cp = (*g).yytext_r;
        while cp < (*g).yy_c_buf_p {
            let c = if *cp != 0 { YY_EC[*cp as usize] } else { 1 };
            if YY_ACCEPT[state as usize] != 0 {
                (*g).yy_last_accepting_state = state;
                (*g).yy_last_accepting_cpos = cp;
            }
            state = dfa_next(state, c);
            cp = cp.add(1);
        }
        state
    }
}

/// `yy_try_NUL_trans(state)`: 0 if the NUL jams.
///
/// # Safety
///
/// `g` points to a live scanner.
unsafe fn yy_try_nul_trans(g: *mut Guts, state: i32) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let cp = (*g).yy_c_buf_p;
        if YY_ACCEPT[state as usize] != 0 {
            (*g).yy_last_accepting_state = state;
            (*g).yy_last_accepting_cpos = cp;
        }
        let next = dfa_next(state, 1);
        if next == YY_JAM_STATE {
            0
        } else {
            next
        }
    }
}

/// `YY_INPUT(buf, result, max_size)`
///
/// # Safety
///
/// `g` points to a live scanner. `buf` has room for `max_size` bytes.
unsafe fn yy_input(g: *mut Guts, buf: *mut u8, max_size: i32) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = *current_lvalue(g);
        let yyin = (*g).yyin_r;
        if (*b).yy_is_interactive != 0 {
            let mut c = b'*' as i32;
            let mut n = 0i32;
            while n < max_size {
                c = getc(yyin);
                if c == EOF || c == b'\n' as i32 {
                    break;
                }
                *buf.add(n as usize) = c as u8;
                n += 1;
            }
            if c == b'\n' as i32 {
                *buf.add(n as usize) = c as u8;
                n += 1;
            }
            if c == EOF && ferror(yyin) != 0 {
                yy_fatal_error(c"input in flex scanner failed");
            }
            n
        } else {
            *__errno_location() = 0;
            loop {
                let result = fread(buf, 1, max_size as usize, yyin) as i32;
                if !(result == 0 && ferror(yyin) != 0) {
                    return result;
                }
                if *__errno_location() != EINTR {
                    yy_fatal_error(c"input in flex scanner failed");
                }
                *__errno_location() = 0;
                clearerr(yyin);
            }
        }
    }
}

/// `yy_get_next_buffer()`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
unsafe fn yy_get_next_buffer(s: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        let cb = *current_lvalue(g);
        let mut dest = (*cb).yy_ch_buf;
        let mut source = (*g).yytext_r;
        if (*g).yy_c_buf_p > (*cb).yy_ch_buf.offset((*g).yy_n_chars as isize + 1) {
            yy_fatal_error(c"fatal flex scanner internal error--end of buffer missed");
        }
        if (*cb).yy_fill_buffer == 0 {
            return if (*g).yy_c_buf_p.offset_from((*g).yytext_r) == 1 { EOB_ACT_END_OF_FILE } else { EOB_ACT_LAST_MATCH };
        }
        let number_to_move = ((*g).yy_c_buf_p.offset_from((*g).yytext_r) - 1) as i32;
        for _ in 0..number_to_move {
            *dest = *source;
            dest = dest.add(1);
            source = source.add(1);
        }
        if (*cb).yy_buffer_status == YY_BUFFER_EOF_PENDING {
            (*g).yy_n_chars = 0;
            (*cb).yy_n_chars = 0;
        } else {
            let mut num_to_read = (*cb).yy_buf_size - number_to_move - 1;
            while num_to_read <= 0 {
                let b = *current_lvalue(g);
                let yy_c_buf_p_offset = (*g).yy_c_buf_p.offset_from((*b).yy_ch_buf) as i32;
                if (*b).yy_is_our_buffer != 0 {
                    let new_size = (*b).yy_buf_size.wrapping_mul(2);
                    if new_size <= 0 {
                        (*b).yy_buf_size += (*b).yy_buf_size / 8;
                    } else {
                        (*b).yy_buf_size = (*b).yy_buf_size.wrapping_mul(2);
                    }
                    (*b).yy_ch_buf = yyrealloc((*b).yy_ch_buf, ((*b).yy_buf_size + 2) as usize, s);
                } else {
                    (*b).yy_ch_buf = null_mut();
                }
                if (*b).yy_ch_buf.is_null() {
                    yy_fatal_error(c"fatal error - scanner input buffer overflow");
                }
                (*g).yy_c_buf_p = (*b).yy_ch_buf.offset(yy_c_buf_p_offset as isize);
                num_to_read = (**current_lvalue(g)).yy_buf_size - number_to_move - 1;
            }
            if num_to_read > YY_READ_BUF_SIZE {
                num_to_read = YY_READ_BUF_SIZE;
            }
            let at = (**current_lvalue(g)).yy_ch_buf.add(number_to_move as usize);
            (*g).yy_n_chars = yy_input(g, at, num_to_read);
            (**current_lvalue(g)).yy_n_chars = (*g).yy_n_chars;
        }
        let ret_val;
        if (*g).yy_n_chars == 0 {
            if number_to_move == 0 {
                ret_val = EOB_ACT_END_OF_FILE;
                kp_yyrestart((*g).yyin_r, s);
            } else {
                ret_val = EOB_ACT_LAST_MATCH;
                (**current_lvalue(g)).yy_buffer_status = YY_BUFFER_EOF_PENDING;
            }
        } else {
            ret_val = EOB_ACT_CONTINUE_SCAN;
        }
        let g = guts(s);
        if (*g).yy_n_chars + number_to_move > (**current_lvalue(g)).yy_buf_size {
            let new_size = (*g).yy_n_chars + number_to_move + ((*g).yy_n_chars >> 1);
            let b = *current_lvalue(g);
            (*b).yy_ch_buf = yyrealloc((*b).yy_ch_buf, new_size as usize, s);
            if (*b).yy_ch_buf.is_null() {
                yy_fatal_error(c"out of dynamic memory in yy_get_next_buffer()");
            }
            (*b).yy_buf_size = new_size - 2;
        }
        (*g).yy_n_chars += number_to_move;
        let b = *current_lvalue(g);
        *(*b).yy_ch_buf.add((*g).yy_n_chars as usize) = 0;
        *(*b).yy_ch_buf.add((*g).yy_n_chars as usize + 1) = 0;
        (*g).yytext_r = (*b).yy_ch_buf;
        ret_val
    }
}

// --- yylex -------------------------------------------------------------------

enum Step {
    Match,
    FindAction,
    DoAction,
}

/// `yy::parser::symbol_type yylex(void* yyscanner)`
///
/// # Safety
///
/// `ret` is storage for a `symbol_type`; `s` is a live scanner from `yylex_init`.
#[export_name = "_Z5yylexPv"]
pub unsafe extern "C-unwind" fn kp_yylex(ret: *mut u8, s: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        if (*g).yy_init == 0 {
            (*g).yy_init = 1;
            if (*g).yy_start == 0 {
                (*g).yy_start = 1;
            }
            if (*g).yyin_r.is_null() {
                (*g).yyin_r = stdin;
            }
            if (*g).yyout_r.is_null() {
                (*g).yyout_r = stdout;
            }
            if current_buffer(g).is_null() {
                yyensure_buffer_stack(g);
                let b = kp_yy_create_buffer((*g).yyin_r, YY_BUF_SIZE, s);
                *current_lvalue(g) = b;
            }
            yy_load_buffer_state(g);
        }
        loop {
            // One token per pass.
            let g = guts(s);
            let mut cp = (*g).yy_c_buf_p;
            *cp = (*g).yy_hold_char;
            let mut bp = cp;
            let mut state = (*g).yy_start;
            let mut act = 0i32;
            let mut step = Step::Match;
            loop {
                match step {
                    Step::Match => {
                        loop {
                            let c = YY_EC[*cp as usize];
                            if YY_ACCEPT[state as usize] != 0 {
                                (*g).yy_last_accepting_state = state;
                                (*g).yy_last_accepting_cpos = cp;
                            }
                            state = dfa_next(state, c);
                            cp = cp.add(1);
                            if state == YY_JAM_STATE {
                                break;
                            }
                        }
                        cp = (*g).yy_last_accepting_cpos;
                        state = (*g).yy_last_accepting_state;
                        step = Step::FindAction;
                    }
                    Step::FindAction => {
                        act = YY_ACCEPT[state as usize] as i32;
                        // YY_DO_BEFORE_ACTION
                        (*g).yytext_r = bp;
                        (*g).yyleng_r = cp.offset_from(bp) as i32;
                        (*g).yy_hold_char = *cp;
                        *cp = 0;
                        (*g).yy_c_buf_p = cp;
                        step = Step::DoAction;
                    }
                    Step::DoAction => {
                        if (*g).yy_flex_debug_r != 0 {
                            if act == 0 {
                                fprintf(stderr, c"--scanner backing up\n".as_ptr());
                            } else if act < YY_NUM_RULES {
                                fprintf(
                                    stderr,
                                    c"--accepting rule at line %ld (\"%s\")\n".as_ptr(),
                                    YY_RULE_LINENUM[act as usize] as i64,
                                    (*g).yytext_r,
                                );
                            } else if act == YY_NUM_RULES {
                                fprintf(stderr, c"--accepting default rule (\"%s\")\n".as_ptr(), (*g).yytext_r);
                            } else if act == YY_NUM_RULES + 1 {
                                fprintf(stderr, c"--(end of buffer or a NUL)\n".as_ptr());
                            } else {
                                fprintf(stderr, c"--EOF (start condition %d)\n".as_ptr(), ((*g).yy_start - 1) / 2);
                            }
                        }
                        if act == 0 {
                            // Must back up: undo YY_DO_BEFORE_ACTION.
                            *cp = (*g).yy_hold_char;
                            cp = (*g).yy_last_accepting_cpos;
                            state = (*g).yy_last_accepting_state;
                            step = Step::FindAction;
                            continue;
                        }
                        if (1..=YY_NUM_RULES).contains(&act) {
                            match RULE_ACTS[act as usize - 1] {
                                Act::Skip => break,
                                Act::Char => {
                                    sym_empty(ret, *(*g).yytext_r as i8 as i32);
                                    return ret;
                                }
                                Act::Tok(t) => {
                                    sym_empty(ret, t);
                                    return ret;
                                }
                                Act::Str(t) => {
                                    let mut v = StrGuard::new();
                                    let text = (*g).yytext_r;
                                    string_from_raw(v.p(), text, strlen(text.cast()));
                                    v.arm();
                                    sym_string(ret, t, v.p());
                                    v.destroy();
                                    return ret;
                                }
                                Act::Id => {
                                    let mut v = StrGuard::new();
                                    check_escapes(v.p(), (*g).yytext_r);
                                    v.arm();
                                    sym_string(ret, TOK_ID, v.p());
                                    v.destroy();
                                    return ret;
                                }
                                Act::Invalid => throw_invalid_character((*g).yytext_r),
                                Act::Echo => {
                                    fwrite((*g).yytext_r, (*g).yyleng_r as usize, 1, (*g).yyout_r);
                                    break;
                                }
                            }
                        }
                        if act == YY_END_OF_BUFFER + 1 {
                            // YY_STATE_EOF(INITIAL)
                            sym_empty(ret, TOK_END);
                            return ret;
                        }
                        if act != YY_END_OF_BUFFER {
                            yy_fatal_error(c"fatal flex scanner internal error--no action found");
                        }
                        // YY_END_OF_BUFFER
                        let amount = (cp.offset_from((*g).yytext_r) - 1) as i32;
                        *cp = (*g).yy_hold_char;
                        let cb = *current_lvalue(g);
                        if (*cb).yy_buffer_status == YY_BUFFER_NEW {
                            (*g).yy_n_chars = (*cb).yy_n_chars;
                            (*cb).yy_input_file = (*g).yyin_r;
                            (*cb).yy_buffer_status = YY_BUFFER_NORMAL;
                        }
                        if (*g).yy_c_buf_p <= (*cb).yy_ch_buf.offset((*g).yy_n_chars as isize) {
                            // This was really a NUL.
                            (*g).yy_c_buf_p = (*g).yytext_r.offset(amount as isize);
                            state = yy_get_previous_state(g);
                            let next = yy_try_nul_trans(g, state);
                            bp = (*g).yytext_r;
                            if next != 0 {
                                (*g).yy_c_buf_p = (*g).yy_c_buf_p.add(1);
                                cp = (*g).yy_c_buf_p;
                                state = next;
                                step = Step::Match;
                            } else {
                                cp = (*g).yy_last_accepting_cpos;
                                state = (*g).yy_last_accepting_state;
                                step = Step::FindAction;
                            }
                            continue;
                        }
                        match yy_get_next_buffer(s) {
                            EOB_ACT_END_OF_FILE => {
                                (*g).yy_did_buffer_switch_on_eof = 0;
                                // yywrap() is 1 (noyywrap).
                                (*g).yy_c_buf_p = (*g).yytext_r;
                                act = YY_END_OF_BUFFER + (((*g).yy_start - 1) / 2) + 1;
                                step = Step::DoAction;
                            }
                            EOB_ACT_CONTINUE_SCAN => {
                                (*g).yy_c_buf_p = (*g).yytext_r.offset(amount as isize);
                                state = yy_get_previous_state(g);
                                cp = (*g).yy_c_buf_p;
                                bp = (*g).yytext_r;
                                step = Step::Match;
                            }
                            EOB_ACT_LAST_MATCH => {
                                (*g).yy_c_buf_p = (**current_lvalue(g)).yy_ch_buf.offset((*g).yy_n_chars as isize);
                                state = yy_get_previous_state(g);
                                cp = (*g).yy_c_buf_p;
                                bp = (*g).yytext_r;
                                step = Step::FindAction;
                            }
                            _ => break,
                        }
                    }
                }
            }
        }
    }
}

/// `TOK_ID`
const TOK_ID: i32 = 284;

/// `throw yy::parser::syntax_error("invalid character: " + std::string(yytext));`
///
/// # Safety
///
/// `text` points to a NUL-terminated string.
#[cold]
unsafe fn throw_invalid_character(text: *const u8) -> ! {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let pe = PendingException::new(16);
        let mut a = StrGuard::new();
        string_from_raw(a.p(), text, strlen(text.cast()));
        a.arm();
        // insert(0, const char*) = _M_replace(0, 0, s, strlen(s)). Done in Rust:
        // the out-of-line instantiation lives in query_flex.o, and naming it
        // would pull that object back into any link that lists the parser archive.
        crate::serializer::s_prepend(a.p(), b"invalid character: ");
        let mut b = StrGuard::new();
        string_move(b.p(), a.p());
        b.arm();
        runtime_error_c1_string(pe.ptr(), b.p());
        *(pe.ptr() as *mut *const u8) = core::ptr::addr_of!(SYNTAX_ERROR_TV).add(16);
        b.destroy();
        a.destroy();
        pe.throw(core::ptr::addr_of!(SYNTAX_ERROR_TI), syntax_error_d1_c)
    }
}

// --- buffers -----------------------------------------------------------------

/// `void yyrestart(FILE*, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z9yyrestartP8_IO_FILEPv"]
pub unsafe extern "C" fn kp_yyrestart(input_file: *mut u8, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        if current_buffer(g).is_null() {
            yyensure_buffer_stack(g);
            let b = kp_yy_create_buffer((*g).yyin_r, YY_BUF_SIZE, s);
            *current_lvalue(g) = b;
        }
        yy_init_buffer(current_buffer(g), input_file, s);
        yy_load_buffer_state(g);
    }
}

/// `void yy_switch_to_buffer(YY_BUFFER_STATE, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. `new_buffer` is one of its buffers.
#[export_name = "_Z19yy_switch_to_bufferP15yy_buffer_statePv"]
pub unsafe extern "C" fn kp_yy_switch_to_buffer(new_buffer: *mut Buf, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        yyensure_buffer_stack(g);
        let cur = current_buffer(g);
        if cur == new_buffer {
            return;
        }
        if !cur.is_null() {
            *(*g).yy_c_buf_p = (*g).yy_hold_char;
            (*cur).yy_buf_pos = (*g).yy_c_buf_p;
            (*cur).yy_n_chars = (*g).yy_n_chars;
        }
        *current_lvalue(g) = new_buffer;
        yy_load_buffer_state(g);
        (*g).yy_did_buffer_switch_on_eof = 1;
    }
}

/// `YY_BUFFER_STATE yy_create_buffer(FILE*, int size, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z16yy_create_bufferP8_IO_FILEiPv"]
pub unsafe extern "C" fn kp_yy_create_buffer(file: *mut u8, size: i32, s: *mut u8) -> *mut Buf {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = yyalloc(core::mem::size_of::<Buf>(), s) as *mut Buf;
        if b.is_null() {
            yy_fatal_error(c"out of dynamic memory in yy_create_buffer()");
        }
        (*b).yy_buf_size = size;
        (*b).yy_ch_buf = yyalloc(((*b).yy_buf_size + 2) as usize, s);
        if (*b).yy_ch_buf.is_null() {
            yy_fatal_error(c"out of dynamic memory in yy_create_buffer()");
        }
        (*b).yy_is_our_buffer = 1;
        yy_init_buffer(b, file, s);
        b
    }
}

/// `void yy_delete_buffer(YY_BUFFER_STATE, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. `b` is null or one of its buffers, not used again.
#[export_name = "_Z16yy_delete_bufferP15yy_buffer_statePv"]
pub unsafe extern "C" fn kp_yy_delete_buffer(b: *mut Buf, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        if b.is_null() {
            return;
        }
        if b == current_buffer(g) {
            *current_lvalue(g) = null_mut();
        }
        if (*b).yy_is_our_buffer != 0 {
            yyfree((*b).yy_ch_buf, s);
        }
        yyfree(b as *mut u8, s);
    }
}

/// `void yy_flush_buffer(YY_BUFFER_STATE, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. `b` is null or one of its buffers.
#[export_name = "_Z15yy_flush_bufferP15yy_buffer_statePv"]
pub unsafe extern "C" fn yy_flush_buffer(b: *mut Buf, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if b.is_null() {
            return;
        }
        (*b).yy_n_chars = 0;
        *(*b).yy_ch_buf = 0;
        *(*b).yy_ch_buf.add(1) = 0;
        (*b).yy_buf_pos = (*b).yy_ch_buf;
        (*b).yy_at_bol = 1;
        (*b).yy_buffer_status = YY_BUFFER_NEW;
        if b == current_buffer(guts(s)) {
            yy_load_buffer_state(guts(s));
        }
    }
}

/// `void yypush_buffer_state(YY_BUFFER_STATE, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. `new_buffer` is null or one of its buffers.
#[export_name = "_Z19yypush_buffer_stateP15yy_buffer_statePv"]
pub unsafe extern "C" fn kp_yypush_buffer_state(new_buffer: *mut Buf, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        if new_buffer.is_null() {
            return;
        }
        yyensure_buffer_stack(g);
        let cur = current_buffer(g);
        if !cur.is_null() {
            *(*g).yy_c_buf_p = (*g).yy_hold_char;
            (*cur).yy_buf_pos = (*g).yy_c_buf_p;
            (*cur).yy_n_chars = (*g).yy_n_chars;
        }
        if !current_buffer(g).is_null() {
            (*g).yy_buffer_stack_top += 1;
        }
        *current_lvalue(g) = new_buffer;
        yy_load_buffer_state(g);
        (*g).yy_did_buffer_switch_on_eof = 1;
    }
}

/// `void yypop_buffer_state(yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z18yypop_buffer_statePv"]
pub unsafe extern "C" fn kp_yypop_buffer_state(s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        if current_buffer(g).is_null() {
            return;
        }
        kp_yy_delete_buffer(current_buffer(g), s);
        *current_lvalue(g) = null_mut();
        if (*g).yy_buffer_stack_top > 0 {
            (*g).yy_buffer_stack_top -= 1;
        }
        if !current_buffer(g).is_null() {
            yy_load_buffer_state(g);
            (*g).yy_did_buffer_switch_on_eof = 1;
        }
    }
}

/// `YY_BUFFER_STATE yy_scan_buffer(char* base, yy_size_t size, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. `base` points to `size` writable bytes, the last
/// two of them NUL, that outlive the buffer.
#[export_name = "_Z14yy_scan_bufferPcmPv"]
pub unsafe extern "C" fn kp_yy_scan_buffer(base: *mut u8, size: usize, s: *mut u8) -> *mut Buf {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if size < 2 || *base.add(size - 2) != 0 || *base.add(size - 1) != 0 {
            return null_mut();
        }
        let b = yyalloc(core::mem::size_of::<Buf>(), s) as *mut Buf;
        if b.is_null() {
            yy_fatal_error(c"out of dynamic memory in yy_scan_buffer()");
        }
        (*b).yy_buf_size = (size - 2) as i32;
        (*b).yy_ch_buf = base;
        (*b).yy_buf_pos = base;
        (*b).yy_is_our_buffer = 0;
        (*b).yy_input_file = null_mut();
        (*b).yy_n_chars = (*b).yy_buf_size;
        (*b).yy_is_interactive = 0;
        (*b).yy_at_bol = 1;
        (*b).yy_fill_buffer = 0;
        (*b).yy_buffer_status = YY_BUFFER_NEW;
        kp_yy_switch_to_buffer(b, s);
        b
    }
}

/// `YY_BUFFER_STATE yy_scan_string(const char*, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. `yystr` points to a NUL-terminated string.
#[export_name = "_Z14yy_scan_stringPKcPv"]
pub unsafe extern "C" fn kp_yy_scan_string(yystr: *const u8, s: *mut u8) -> *mut Buf {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        kp_yy_scan_bytes(yystr, strlen(yystr.cast()) as i32, s)
    }
}

/// `YY_BUFFER_STATE yy_scan_bytes(const char*, int len, yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. `bytes` points to `len` readable bytes.
#[export_name = "_Z13yy_scan_bytesPKciPv"]
pub unsafe extern "C" fn kp_yy_scan_bytes(bytes: *const u8, len: i32, s: *mut u8) -> *mut Buf {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let n = (len + 2) as usize;
        let buf = yyalloc(n, s);
        if buf.is_null() {
            yy_fatal_error(c"out of dynamic memory in yy_scan_bytes()");
        }
        for i in 0..len.max(0) as usize {
            *buf.add(i) = *bytes.add(i);
        }
        *buf.offset(len as isize) = 0;
        *buf.offset(len as isize + 1) = 0;
        let b = kp_yy_scan_buffer(buf, n, s);
        if b.is_null() {
            yy_fatal_error(c"bad buffer in yy_scan_bytes()");
        }
        (*b).yy_is_our_buffer = 1;
        b
    }
}

// --- accessors ---------------------------------------------------------------

/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z11yyget_extraPv"]
pub unsafe extern "C" fn kp_yyget_extra(s: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yyextra_r
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z12yyget_linenoPv"]
pub unsafe extern "C" fn kp_yyget_lineno(s: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = current_buffer(guts(s));
        if b.is_null() {
            0
        } else {
            (*b).yy_bs_lineno
        }
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z12yyget_columnPv"]
pub unsafe extern "C" fn kp_yyget_column(s: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = current_buffer(guts(s));
        if b.is_null() {
            0
        } else {
            (*b).yy_bs_column
        }
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z8yyget_inPv"]
pub unsafe extern "C" fn kp_yyget_in(s: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yyin_r
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z9yyget_outPv"]
pub unsafe extern "C" fn kp_yyget_out(s: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yyout_r
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z10yyget_lengPv"]
pub unsafe extern "C" fn kp_yyget_leng(s: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yyleng_r
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z10yyget_textPv"]
pub unsafe extern "C" fn kp_yyget_text(s: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yytext_r
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z11yyset_extraPvS_"]
pub unsafe extern "C" fn kp_yyset_extra(user_defined: *mut u8, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yyextra_r = user_defined;
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z12yyset_linenoiPv"]
pub unsafe extern "C" fn kp_yyset_lineno(line_number: i32, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = current_buffer(guts(s));
        if b.is_null() {
            yy_fatal_error(c"yyset_lineno called with no buffer");
        }
        (*b).yy_bs_lineno = line_number;
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z12yyset_columniPv"]
pub unsafe extern "C" fn kp_yyset_column(column_no: i32, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let b = current_buffer(guts(s));
        if b.is_null() {
            yy_fatal_error(c"yyset_column called with no buffer");
        }
        (*b).yy_bs_column = column_no;
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z8yyset_inP8_IO_FILEPv"]
pub unsafe extern "C" fn kp_yyset_in(in_str: *mut u8, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yyin_r = in_str;
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z9yyset_outP8_IO_FILEPv"]
pub unsafe extern "C" fn kp_yyset_out(out_str: *mut u8, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yyout_r = out_str;
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z11yyget_debugPv"]
pub unsafe extern "C" fn kp_yyget_debug(s: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yy_flex_debug_r
    }
}
/// # Safety
///
/// `s` is a live scanner from `yylex_init`.
#[export_name = "_Z11yyset_debugiPv"]
pub unsafe extern "C" fn kp_yyset_debug(bdebug: i32, s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yy_flex_debug_r = bdebug;
    }
}

// --- lifetime ----------------------------------------------------------------

/// `yy_init_globals()`
///
/// # Safety
///
/// `g` points to a live scanner.
unsafe fn yy_init_globals(g: *mut Guts) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*g).yy_buffer_stack = null_mut();
        (*g).yy_buffer_stack_top = 0;
        (*g).yy_buffer_stack_max = 0;
        (*g).yy_c_buf_p = null_mut();
        (*g).yy_init = 0;
        (*g).yy_start = 0;
        (*g).yy_start_stack_ptr = 0;
        (*g).yy_start_stack_depth = 0;
        (*g).yy_start_stack = null_mut();
        (*g).yyin_r = null_mut();
        (*g).yyout_r = null_mut();
        0
    }
}

/// `int yylex_init(yyscan_t*)`
///
/// # Safety
///
/// `ptr_yy_globals` is null or writable.
#[export_name = "_Z10yylex_initPPv"]
pub unsafe extern "C" fn kp_yylex_init(ptr_yy_globals: *mut *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        if ptr_yy_globals.is_null() {
            *__errno_location() = EINVAL;
            return 1;
        }
        *ptr_yy_globals = yyalloc(core::mem::size_of::<Guts>(), null_mut());
        if (*ptr_yy_globals).is_null() {
            *__errno_location() = ENOMEM;
            return 1;
        }
        core::ptr::write_bytes(*ptr_yy_globals, 0, core::mem::size_of::<Guts>());
        yy_init_globals(guts(*ptr_yy_globals))
    }
}

/// `int yylex_init_extra(YY_EXTRA_TYPE, yyscan_t*)`
///
/// # Safety
///
/// `ptr_yy_globals` is null or writable.
#[export_name = "_Z16yylex_init_extraPvPS_"]
pub unsafe extern "C" fn kp_yylex_init_extra(user_defined: *mut u8, ptr_yy_globals: *mut *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let mut dummy = core::mem::MaybeUninit::<Guts>::uninit();
        let dummy_p = dummy.as_mut_ptr() as *mut u8;
        kp_yyset_extra(user_defined, dummy_p);
        if ptr_yy_globals.is_null() {
            *__errno_location() = EINVAL;
            return 1;
        }
        *ptr_yy_globals = yyalloc(core::mem::size_of::<Guts>(), dummy_p);
        if (*ptr_yy_globals).is_null() {
            *__errno_location() = ENOMEM;
            return 1;
        }
        core::ptr::write_bytes(*ptr_yy_globals, 0, core::mem::size_of::<Guts>());
        kp_yyset_extra(user_defined, *ptr_yy_globals);
        yy_init_globals(guts(*ptr_yy_globals))
    }
}

/// `int yylex_destroy(yyscan_t)`
///
/// # Safety
///
/// `s` is a live scanner from `yylex_init`. Not used again.
#[export_name = "_Z13yylex_destroyPv"]
pub unsafe extern "C" fn kp_yylex_destroy(s: *mut u8) -> i32 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        let g = guts(s);
        while !current_buffer(g).is_null() {
            kp_yy_delete_buffer(current_buffer(g), s);
            *current_lvalue(g) = null_mut();
            kp_yypop_buffer_state(s);
        }
        yyfree((*g).yy_buffer_stack as *mut u8, s);
        (*g).yy_buffer_stack = null_mut();
        yyfree((*g).yy_start_stack as *mut u8, s);
        (*g).yy_start_stack = null_mut();
        yy_init_globals(g);
        yyfree(s, s);
        0
    }
}

/// `void* yyalloc(yy_size_t, yyscan_t)`
#[export_name = "_Z7yyallocmPv"]
pub extern "C" fn yyalloc(size: usize, _s: *mut u8) -> *mut u8 {
    // SAFETY: `malloc` accepts any size.
    unsafe { malloc(size).cast() }
}
/// `void* yyrealloc(void*, yy_size_t, yyscan_t)`
///
/// # Safety
///
/// `p` is null or a live allocation from `yyalloc`/`yyrealloc`.
#[export_name = "_Z9yyreallocPvmS_"]
pub unsafe extern "C" fn yyrealloc(p: *mut u8, size: usize, _s: *mut u8) -> *mut u8 {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        realloc(p.cast(), size).cast()
    }
}
/// `void yyfree(void*, yyscan_t)`
///
/// # Safety
///
/// `p` is null or a live allocation from `yyalloc`/`yyrealloc`, not used again.
#[export_name = "_Z6yyfreePvS_"]
pub unsafe extern "C" fn yyfree(p: *mut u8, _s: *mut u8) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        free(p.cast())
    }
}

/// `void ParserDriver::scan_begin(yyscan_t, bool trace_scanning)`
///
/// # Safety
///
/// `this` points to a live `ParserDriver` whose parse buffer ends in two
/// NUL bytes; `s` is a live scanner from `yylex_init`.
#[export_name = "_ZN5realm12query_parser12ParserDriver10scan_beginEPvb"]
pub unsafe extern "C" fn kp_scan_begin(this: *mut u8, s: *mut u8, trace_scanning: u32) {
    // SAFETY: the caller's contract (see `# Safety`).
    unsafe {
        (*guts(s)).yy_flex_debug_r = (trace_scanning as u8) as i32;
        let data = *(this.add(DRIVER_PARSE_BUFFER) as *const *mut u8);
        let size = *(this.add(DRIVER_PARSE_BUFFER + 8) as *const usize);
        // int(parse_buffer.size()), then back to yy_size_t (sign-extended).
        kp_yy_scan_buffer(data, size as i32 as isize as usize, s);
    }
}
