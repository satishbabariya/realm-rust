//! `nlohmann::json::parse(std::string_view, nullptr, false)`: the 3.11.2
//! lexer, the SAX parser loop and `json_sax_dom_parser`, mirrored with their
//! heap use.
//!
//! The parser never throws here (`allow_exceptions = false`), but the C++
//! still builds every error message and exception object on the way to
//! `json_sax_dom_parser::parse_error`, so those strings are built too: the
//! `concat` helpers reserve exactly, `exception_message` appends, and the
//! `std::runtime_error` inside the exception is libstdc++'s own (its
//! copy-on-write string allocates). The temporaries are made in the order
//! GCC evaluates the arguments (right to left) and destroyed in reverse.

use super::dom::{assign_k, ObjKind, StdMap, VecBool, VecChar, Vector, J};
use core::marker::PhantomData;
use crate::serializer::{s_append, s_bytes, s_ptr, string_push_back, string_reserve};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ffi::c_char;
use core::ptr::null_mut;

#[allow(clashing_extern_declarations)]
extern "C" {
    fn localeconv() -> *const *const c_char;
    fn strtoull(s: *const c_char, end: *mut *mut c_char, base: i32) -> u64;
    fn strtoll(s: *const c_char, end: *mut *mut c_char, base: i32) -> i64;
    fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    fn __errno_location() -> *mut i32;
    #[link_name = "_ZNSt13runtime_errorD1Ev"]
    fn runtime_error_d1(this: *mut u8);
}
extern "C-unwind" {
    #[link_name = "_ZNSt13runtime_errorC1EPKc"]
    fn runtime_error_c1(this: *mut u8, what: *const u8);
}

// lexer_base::token_type
type Tok = u8;
const UNINITIALIZED: Tok = 0;
const LITERAL_TRUE: Tok = 1;
const LITERAL_FALSE: Tok = 2;
const LITERAL_NULL: Tok = 3;
const VALUE_STRING: Tok = 4;
const VALUE_UNSIGNED: Tok = 5;
const VALUE_INTEGER: Tok = 6;
const VALUE_FLOAT: Tok = 7;
const BEGIN_ARRAY: Tok = 8;
const BEGIN_OBJECT: Tok = 9;
const END_ARRAY: Tok = 10;
const END_OBJECT: Tok = 11;
const NAME_SEPARATOR: Tok = 12;
const VALUE_SEPARATOR: Tok = 13;
const PARSE_ERROR: Tok = 14;
const END_OF_INPUT: Tok = 15;
const LITERAL_OR_VALUE: Tok = 16;

const EOF: i32 = -1;

fn token_type_name(t: Tok) -> &'static [u8] {
    match t {
        UNINITIALIZED => b"<uninitialized>",
        LITERAL_TRUE => b"true literal",
        LITERAL_FALSE => b"false literal",
        LITERAL_NULL => b"null literal",
        VALUE_STRING => b"string literal",
        VALUE_UNSIGNED | VALUE_INTEGER | VALUE_FLOAT => b"number literal",
        BEGIN_ARRAY => b"'['",
        BEGIN_OBJECT => b"'{'",
        END_ARRAY => b"']'",
        END_OBJECT => b"'}'",
        NAME_SEPARATOR => b"':'",
        VALUE_SEPARATOR => b"','",
        PARSE_ERROR => b"<parse error>",
        END_OF_INPUT => b"end of input",
        LITERAL_OR_VALUE => b"'[', '{', or a literal",
        _ => b"unknown token",
    }
}

/// A `std::string` local that stays where it was built (a short string
/// points into itself).
#[repr(C, align(8))]
struct Str([u8; 32]);

impl Str {
    const fn uninit() -> Str {
        Str([0; 32])
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr()
    }
    unsafe fn bytes<'a>(&mut self) -> &'a [u8] {
        s_bytes(self.p())
    }
}

/// `concat(args...)` into the uninitialized string at `out`: one
/// `reserve(total)`, then the appends (which then never reallocate).
unsafe fn concat(out: *mut u8, parts: &[&[u8]]) {
    std_string_from_bytes(out, b"");
    string_reserve(out, parts.iter().map(|p| p.len()).sum());
    for p in parts {
        s_append(out, p);
    }
}

// ---------------------------------------------------------------------------
// lexer<basic_json, iterator_input_adapter<const char*>>
// ---------------------------------------------------------------------------

struct Lexer<'a> {
    input: &'a [u8],
    pos: usize,
    current: i32,
    next_unget: bool,
    chars_read_total: usize,
    chars_read_current_line: usize,
    lines_read: usize,
    token_string: VecChar,
    /// The `token_buffer` string (kept outside so it never moves).
    token_buffer: *mut u8,
    error_message: &'static [u8],
    value_integer: i64,
    value_unsigned: u64,
    value_float: f64,
    decimal_point_char: u8,
}

impl Lexer<'_> {
    unsafe fn get(&mut self) -> i32 {
        self.chars_read_total += 1;
        self.chars_read_current_line += 1;
        if self.next_unget {
            self.next_unget = false;
        } else if self.pos < self.input.len() {
            self.current = self.input[self.pos] as i32;
            self.pos += 1;
        } else {
            self.current = EOF;
        }
        if self.current != EOF {
            let c = self.current as u8;
            self.token_string.emplace_back(|| c);
        }
        if self.current == b'\n' as i32 {
            self.lines_read += 1;
            self.chars_read_current_line = 0;
        }
        self.current
    }

    fn unget(&mut self) {
        self.next_unget = true;
        self.chars_read_total -= 1;
        if self.chars_read_current_line == 0 {
            if self.lines_read > 0 {
                self.lines_read -= 1;
            }
        } else {
            self.chars_read_current_line -= 1;
        }
        if self.current != EOF {
            unsafe { self.token_string.pop_back() };
        }
    }

    unsafe fn add(&mut self, c: i32) {
        string_push_back(self.token_buffer, c as u8);
    }

    unsafe fn reset(&mut self) {
        // token_buffer.clear()
        *self.token_buffer.add(8).cast::<usize>() = 0;
        *s_ptr(self.token_buffer) = 0;
        self.token_string.e = self.token_string.b;
        let c = self.current as u8;
        self.token_string.emplace_back(|| c);
    }

    /// `get_token_string()` into the uninitialized string at `out`.
    unsafe fn get_token_string(&self, out: *mut u8) {
        std_string_from_bytes(out, b"");
        let mut p = self.token_string.b;
        while p != self.token_string.e {
            let c = *p;
            if c <= 0x1f {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                let cs = [b'<', b'U', b'+', b'0', b'0', HEX[(c >> 4) as usize], HEX[(c & 15) as usize], b'>'];
                s_append(out, &cs);
            } else {
                string_push_back(out, c);
            }
            p = p.add(1);
        }
    }

    unsafe fn get_codepoint(&mut self) -> i32 {
        let mut codepoint = 0i32;
        for factor in [12u32, 8, 4, 0] {
            let c = self.get();
            let d = match c {
                0x30..=0x39 => c as u32 - 0x30,
                0x41..=0x46 => c as u32 - 0x37,
                0x61..=0x66 => c as u32 - 0x57,
                _ => return -1,
            };
            codepoint += (d << factor) as i32;
        }
        codepoint
    }

    unsafe fn next_byte_in_range(&mut self, ranges: &[i32]) -> bool {
        self.add(self.current);
        for r in ranges.chunks(2) {
            let c = self.get();
            if r[0] <= c && c <= r[1] {
                self.add(c);
            } else {
                self.error_message = b"invalid string: ill-formed UTF-8 byte";
                return false;
            }
        }
        true
    }

    unsafe fn scan_string(&mut self) -> Tok {
        self.reset();
        loop {
            let c = self.get();
            match c {
                EOF => {
                    self.error_message = b"invalid string: missing closing quote";
                    return PARSE_ERROR;
                }
                0x22 => return VALUE_STRING,
                0x5c => {
                    match self.get() {
                        0x22 => self.add(0x22),
                        0x5c => self.add(0x5c),
                        0x2f => self.add(0x2f),
                        0x62 => self.add(0x08),
                        0x66 => self.add(0x0c),
                        0x6e => self.add(0x0a),
                        0x72 => self.add(0x0d),
                        0x74 => self.add(0x09),
                        0x75 => {
                            let codepoint1 = self.get_codepoint();
                            let mut codepoint = codepoint1;
                            if codepoint1 == -1 {
                                self.error_message = b"invalid string: '\\u' must be followed by 4 hex digits";
                                return PARSE_ERROR;
                            }
                            if (0xD800..=0xDBFF).contains(&codepoint1) {
                                if self.get() == 0x5c && self.get() == 0x75 {
                                    let codepoint2 = self.get_codepoint();
                                    if codepoint2 == -1 {
                                        self.error_message = b"invalid string: '\\u' must be followed by 4 hex digits";
                                        return PARSE_ERROR;
                                    }
                                    if (0xDC00..=0xDFFF).contains(&codepoint2) {
                                        codepoint = (((codepoint1 as u32) << 10) + codepoint2 as u32)
                                            .wrapping_sub(0x35FDC00) as i32;
                                    } else {
                                        self.error_message =
                                            b"invalid string: surrogate U+D800..U+DBFF must be followed by U+DC00..U+DFFF";
                                        return PARSE_ERROR;
                                    }
                                } else {
                                    self.error_message =
                                        b"invalid string: surrogate U+D800..U+DBFF must be followed by U+DC00..U+DFFF";
                                    return PARSE_ERROR;
                                }
                            } else if (0xDC00..=0xDFFF).contains(&codepoint1) {
                                self.error_message = b"invalid string: surrogate U+DC00..U+DFFF must follow U+D800..U+DBFF";
                                return PARSE_ERROR;
                            }
                            let cp = codepoint as u32;
                            if cp < 0x80 {
                                self.add(cp as i32);
                            } else if cp <= 0x7FF {
                                self.add((0xC0 | (cp >> 6)) as i32);
                                self.add((0x80 | (cp & 0x3F)) as i32);
                            } else if cp <= 0xFFFF {
                                self.add((0xE0 | (cp >> 12)) as i32);
                                self.add((0x80 | ((cp >> 6) & 0x3F)) as i32);
                                self.add((0x80 | (cp & 0x3F)) as i32);
                            } else {
                                self.add((0xF0 | (cp >> 18)) as i32);
                                self.add((0x80 | ((cp >> 12) & 0x3F)) as i32);
                                self.add((0x80 | ((cp >> 6) & 0x3F)) as i32);
                                self.add((0x80 | (cp & 0x3F)) as i32);
                            }
                        }
                        _ => {
                            self.error_message = b"invalid string: forbidden character after backslash";
                            return PARSE_ERROR;
                        }
                    }
                }
                0x00..=0x1f => {
                    self.error_message = CONTROL_MESSAGES[c as usize];
                    return PARSE_ERROR;
                }
                0x20..=0x7f => self.add(c),
                0xC2..=0xDF => {
                    if !self.next_byte_in_range(&[0x80, 0xBF]) {
                        return PARSE_ERROR;
                    }
                }
                0xE0 => {
                    if !self.next_byte_in_range(&[0xA0, 0xBF, 0x80, 0xBF]) {
                        return PARSE_ERROR;
                    }
                }
                0xE1..=0xEC | 0xEE | 0xEF => {
                    if !self.next_byte_in_range(&[0x80, 0xBF, 0x80, 0xBF]) {
                        return PARSE_ERROR;
                    }
                }
                0xED => {
                    if !self.next_byte_in_range(&[0x80, 0x9F, 0x80, 0xBF]) {
                        return PARSE_ERROR;
                    }
                }
                0xF0 => {
                    if !self.next_byte_in_range(&[0x90, 0xBF, 0x80, 0xBF, 0x80, 0xBF]) {
                        return PARSE_ERROR;
                    }
                }
                0xF1..=0xF3 => {
                    if !self.next_byte_in_range(&[0x80, 0xBF, 0x80, 0xBF, 0x80, 0xBF]) {
                        return PARSE_ERROR;
                    }
                }
                0xF4 => {
                    if !self.next_byte_in_range(&[0x80, 0x8F, 0x80, 0xBF, 0x80, 0xBF]) {
                        return PARSE_ERROR;
                    }
                }
                _ => {
                    self.error_message = b"invalid string: ill-formed UTF-8 byte";
                    return PARSE_ERROR;
                }
            }
        }
    }

    unsafe fn scan_number(&mut self) -> Tok {
        fn digit(c: i32) -> bool {
            (0x30..=0x39).contains(&c)
        }
        #[derive(Clone, Copy)]
        enum St {
            Minus,
            Zero,
            Any1,
            Decimal1,
            Decimal2,
            Exponent,
            Sign,
            Any2,
            Done,
        }
        self.reset();
        let mut number_type = VALUE_UNSIGNED;
        let c = self.current;
        let mut st = if c == b'-' as i32 {
            St::Minus
        } else if c == b'0' as i32 {
            St::Zero
        } else {
            St::Any1
        };
        self.add(c);
        loop {
            st = match st {
                St::Minus => {
                    number_type = VALUE_INTEGER;
                    let c = self.get();
                    if c == b'0' as i32 {
                        self.add(c);
                        St::Zero
                    } else if digit(c) {
                        self.add(c);
                        St::Any1
                    } else {
                        self.error_message = b"invalid number; expected digit after '-'";
                        return PARSE_ERROR;
                    }
                }
                St::Zero => {
                    let c = self.get();
                    if c == b'.' as i32 {
                        self.add(self.decimal_point_char as i32);
                        St::Decimal1
                    } else if c == b'e' as i32 || c == b'E' as i32 {
                        self.add(c);
                        St::Exponent
                    } else {
                        St::Done
                    }
                }
                St::Any1 => {
                    let c = self.get();
                    if digit(c) {
                        self.add(c);
                        St::Any1
                    } else if c == b'.' as i32 {
                        self.add(self.decimal_point_char as i32);
                        St::Decimal1
                    } else if c == b'e' as i32 || c == b'E' as i32 {
                        self.add(c);
                        St::Exponent
                    } else {
                        St::Done
                    }
                }
                St::Decimal1 => {
                    number_type = VALUE_FLOAT;
                    let c = self.get();
                    if digit(c) {
                        self.add(c);
                        St::Decimal2
                    } else {
                        self.error_message = b"invalid number; expected digit after '.'";
                        return PARSE_ERROR;
                    }
                }
                St::Decimal2 => {
                    let c = self.get();
                    if digit(c) {
                        self.add(c);
                        St::Decimal2
                    } else if c == b'e' as i32 || c == b'E' as i32 {
                        self.add(c);
                        St::Exponent
                    } else {
                        St::Done
                    }
                }
                St::Exponent => {
                    number_type = VALUE_FLOAT;
                    let c = self.get();
                    if c == b'+' as i32 || c == b'-' as i32 {
                        self.add(c);
                        St::Sign
                    } else if digit(c) {
                        self.add(c);
                        St::Any2
                    } else {
                        self.error_message = b"invalid number; expected '+', '-', or digit after exponent";
                        return PARSE_ERROR;
                    }
                }
                St::Sign => {
                    let c = self.get();
                    if digit(c) {
                        self.add(c);
                        St::Any2
                    } else {
                        self.error_message = b"invalid number; expected digit after exponent sign";
                        return PARSE_ERROR;
                    }
                }
                St::Any2 => {
                    let c = self.get();
                    if digit(c) {
                        self.add(c);
                        St::Any2
                    } else {
                        St::Done
                    }
                }
                St::Done => break,
            };
        }
        self.unget();
        let data = s_ptr(self.token_buffer).cast::<c_char>();
        let mut endptr: *mut c_char = null_mut();
        *__errno_location() = 0;
        if number_type == VALUE_UNSIGNED {
            let x = strtoull(data, &mut endptr, 10);
            if *__errno_location() == 0 {
                self.value_unsigned = x;
                return VALUE_UNSIGNED;
            }
        } else if number_type == VALUE_INTEGER {
            let x = strtoll(data, &mut endptr, 10);
            if *__errno_location() == 0 {
                self.value_integer = x;
                return VALUE_INTEGER;
            }
        }
        self.value_float = strtod(data, &mut endptr);
        VALUE_FLOAT
    }

    unsafe fn scan_literal(&mut self, text: &[u8], ret: Tok) -> Tok {
        for &want in &text[1..] {
            // to_char_type(get()): EOF reads as 0xFF, which no literal has.
            if self.get() as u8 != want {
                self.error_message = b"invalid literal";
                return PARSE_ERROR;
            }
        }
        ret
    }

    unsafe fn skip_bom(&mut self) -> bool {
        if self.get() == 0xEF {
            return self.get() == 0xBB && self.get() == 0xBF;
        }
        self.unget();
        true
    }

    unsafe fn scan(&mut self) -> Tok {
        if self.chars_read_total == 0 && !self.skip_bom() {
            self.error_message = b"invalid BOM; must be 0xEF 0xBB 0xBF if given";
            return PARSE_ERROR;
        }
        loop {
            self.get();
            let c = self.current;
            if !(c == b' ' as i32 || c == b'\t' as i32 || c == b'\n' as i32 || c == b'\r' as i32) {
                break;
            }
        }
        match self.current {
            0x5b => BEGIN_ARRAY,
            0x5d => END_ARRAY,
            0x7b => BEGIN_OBJECT,
            0x7d => END_OBJECT,
            0x3a => NAME_SEPARATOR,
            0x2c => VALUE_SEPARATOR,
            0x74 => self.scan_literal(b"true", LITERAL_TRUE),
            0x66 => self.scan_literal(b"false", LITERAL_FALSE),
            0x6e => self.scan_literal(b"null", LITERAL_NULL),
            0x22 => self.scan_string(),
            0x2d | 0x30..=0x39 => self.scan_number(),
            0 | EOF => END_OF_INPUT,
            _ => {
                self.error_message = b"invalid literal";
                PARSE_ERROR
            }
        }
    }
}

static CONTROL_MESSAGES: [&[u8]; 32] = [
    b"invalid string: control character U+0000 (NUL) must be escaped to \\u0000",
    b"invalid string: control character U+0001 (SOH) must be escaped to \\u0001",
    b"invalid string: control character U+0002 (STX) must be escaped to \\u0002",
    b"invalid string: control character U+0003 (ETX) must be escaped to \\u0003",
    b"invalid string: control character U+0004 (EOT) must be escaped to \\u0004",
    b"invalid string: control character U+0005 (ENQ) must be escaped to \\u0005",
    b"invalid string: control character U+0006 (ACK) must be escaped to \\u0006",
    b"invalid string: control character U+0007 (BEL) must be escaped to \\u0007",
    b"invalid string: control character U+0008 (BS) must be escaped to \\u0008 or \\b",
    b"invalid string: control character U+0009 (HT) must be escaped to \\u0009 or \\t",
    b"invalid string: control character U+000A (LF) must be escaped to \\u000A or \\n",
    b"invalid string: control character U+000B (VT) must be escaped to \\u000B",
    b"invalid string: control character U+000C (FF) must be escaped to \\u000C or \\f",
    b"invalid string: control character U+000D (CR) must be escaped to \\u000D or \\r",
    b"invalid string: control character U+000E (SO) must be escaped to \\u000E",
    b"invalid string: control character U+000F (SI) must be escaped to \\u000F",
    b"invalid string: control character U+0010 (DLE) must be escaped to \\u0010",
    b"invalid string: control character U+0011 (DC1) must be escaped to \\u0011",
    b"invalid string: control character U+0012 (DC2) must be escaped to \\u0012",
    b"invalid string: control character U+0013 (DC3) must be escaped to \\u0013",
    b"invalid string: control character U+0014 (DC4) must be escaped to \\u0014",
    b"invalid string: control character U+0015 (NAK) must be escaped to \\u0015",
    b"invalid string: control character U+0016 (SYN) must be escaped to \\u0016",
    b"invalid string: control character U+0017 (ETB) must be escaped to \\u0017",
    b"invalid string: control character U+0018 (CAN) must be escaped to \\u0018",
    b"invalid string: control character U+0019 (EM) must be escaped to \\u0019",
    b"invalid string: control character U+001A (SUB) must be escaped to \\u001A",
    b"invalid string: control character U+001B (ESC) must be escaped to \\u001B",
    b"invalid string: control character U+001C (FS) must be escaped to \\u001C",
    b"invalid string: control character U+001D (GS) must be escaped to \\u001D",
    b"invalid string: control character U+001E (RS) must be escaped to \\u001E",
    b"invalid string: control character U+001F (US) must be escaped to \\u001F",
];

// ---------------------------------------------------------------------------
// json_sax_dom_parser
// ---------------------------------------------------------------------------

/// What the parse builds and how it reports errors.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `json_sax_dom_parser` with `allow_exceptions = false`.
    Dom,
    /// `json_sax_dom_parser` with `allow_exceptions = true`.
    DomThrow,
    /// `json_sax_acceptor`: every event is accepted, nothing is built.
    Accept,
}

/// `json_sax_dom_parser` (or, in `Mode::Accept`, `json_sax_acceptor`).
struct DomParser<K> {
    root: *mut J,
    ref_stack: Vector<*mut J>,
    object_element: *mut J,
    errored: bool,
    mode: Mode,
    _k: PhantomData<K>,
}

impl<K: ObjKind> DomParser<K> {
    unsafe fn handle_value(&mut self, make: impl FnOnce() -> J) -> *mut J {
        if self.mode == Mode::Accept {
            return null_mut();
        }
        if self.ref_stack.b == self.ref_stack.e {
            assign_k::<K>(self.root, make());
            return self.root;
        }
        let top = self.ref_stack.back();
        if (*top).t == super::dom::T_ARRAY {
            return (*(*top).arr()).emplace_back(make);
        }
        assign_k::<K>(self.object_element, make());
        self.object_element
    }

    unsafe fn start(&mut self, make: impl FnOnce() -> J) {
        if self.mode == Mode::Accept {
            return;
        }
        let p = self.handle_value(make);
        self.ref_stack.emplace_back(|| p);
    }

    unsafe fn key(&mut self, k: &[u8]) {
        if self.mode == Mode::Accept {
            return;
        }
        self.object_element = K::index((*self.ref_stack.back()).map(), k);
    }

    unsafe fn end(&mut self) {
        if self.mode == Mode::Accept {
            return;
        }
        self.ref_stack.pop_back();
    }
}

impl<K> Drop for DomParser<K> {
    fn drop(&mut self) {
        unsafe { self.ref_stack.free() }
    }
}

// ---------------------------------------------------------------------------
// parser
// ---------------------------------------------------------------------------

struct Parser<'a> {
    last_token: Tok,
    lexer: Lexer<'a>,
}

/// A `std::runtime_error` (the payload of a json exception), built by
/// libstdc++ so its copy-on-write message allocates as the C++'s does.
#[repr(C, align(8))]
struct RuntimeError {
    obj: [u8; 16],
    live: bool,
}

impl RuntimeError {
    const fn new() -> RuntimeError {
        RuntimeError { obj: [0; 16], live: false }
    }
    unsafe fn build(&mut self, what: *const u8) {
        runtime_error_c1(self.obj.as_mut_ptr(), what);
        self.live = true;
    }
    /// Destroy now (the normal path's explicit order); the drop is then a no-op.
    unsafe fn destroy(&mut self) {
        if self.live {
            self.live = false;
            runtime_error_d1(self.obj.as_mut_ptr());
        }
    }
}

impl Drop for RuntimeError {
    fn drop(&mut self) {
        unsafe { self.destroy() }
    }
}

/// Uninitialized storage for a `std::string` temporary that is disposed when
/// it goes out of scope.
struct Temp(Str);

impl Temp {
    fn new() -> Temp {
        Temp(Str::uninit())
    }
    /// Destroy now, in place (`drop(temp)` would move the string first),
    /// leaving an empty string for the final drop.
    unsafe fn dispose(&mut self) {
        std_string_dispose(self.0.p());
        std_string_from_bytes(self.0.p(), b"");
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0.p()) }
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

impl Parser<'_> {
    unsafe fn get_token(&mut self) -> Tok {
        self.last_token = self.lexer.scan();
        self.last_token
    }

    /// `exception_message(expected, context)` into the uninitialized `out`.
    unsafe fn exception_message(&self, expected: Tok, context: &[u8], out: *mut u8) {
        std_string_from_bytes(out, b"syntax error ");
        if !context.is_empty() {
            let mut t = Temp::new();
            concat(t.0.p(), &[b"while parsing ", context, b" "]);
            s_append(out, t.0.bytes());
        }
        s_append(out, b"- ");
        if self.last_token == PARSE_ERROR {
            let mut ts = Temp::new();
            self.lexer.get_token_string(ts.0.p());
            let mut t = Temp::new();
            concat(t.0.p(), &[self.lexer.error_message, b"; last read: '", ts.0.bytes(), b"'"]);
            s_append(out, t.0.bytes());
            // t, then ts
        } else {
            let mut t = Temp::new();
            concat(t.0.p(), &[b"unexpected ", token_type_name(self.last_token)]);
            s_append(out, t.0.bytes());
        }
        if expected != UNINITIALIZED {
            let mut t = Temp::new();
            concat(t.0.p(), &[b"; expected ", token_type_name(expected)]);
            s_append(out, t.0.bytes());
        }
    }

    /// `exception::name(ename, id)` into the uninitialized `out`.
    unsafe fn exception_name(ename: &[u8], id: u64, out: *mut u8) {
        let mut buf = [0u8; 20];
        let ids = utoa(id, &mut buf);
        concat(out, &[b"[json.exception.", ename, b".", ids, b"] "]);
    }

    /// `sax->parse_error(pos, get_token_string(), parse_error::create(101,
    /// pos, exception_message(expected, context), nullptr))`: always false.
    unsafe fn parse_error<K: ObjKind>(&mut self, sdp: &mut DomParser<K>, expected: Tok, context: &[u8]) -> bool {
        // The `const std::string& context` temporary.
        let mut ctx = Temp::new();
        std_string_from_bytes(ctx.0.p(), context);
        let mut what = Temp::new();
        self.exception_message(expected, ctx.0.bytes(), what.0.p());
        // parse_error::create: concat(name("parse_error", id), "parse error",
        // position_string(pos), ": ", diagnostics(nullptr), what_arg).
        let mut ex = RuntimeError::new();
        {
            let mut w = Temp::new();
            {
                let mut diag = Temp::new();
                std_string_from_bytes(diag.0.p(), b"");
                let mut pos = Temp::new();
                {
                    let mut b1 = [0u8; 20];
                    let mut b2 = [0u8; 20];
                    let col = utoa(self.lexer.chars_read_current_line as u64, &mut b1);
                    let line = utoa(self.lexer.lines_read as u64 + 1, &mut b2);
                    concat(pos.0.p(), &[b" at line ", line, b", column ", col]);
                }
                let mut ename = Temp::new();
                std_string_from_bytes(ename.0.p(), b"parse_error");
                let mut name = Temp::new();
                Self::exception_name(ename.0.bytes(), 101, name.0.p());
                concat(
                    w.0.p(),
                    &[name.0.bytes(), b"parse error", pos.0.bytes(), b": ", diag.0.bytes(), what.0.bytes()],
                );
                // name, ename, pos, diag
            }
            ex.build(s_ptr(w.0.p()));
            // w
        }
        let mut ts = Temp::new();
        self.lexer.get_token_string(ts.0.p());
        sdp.errored = true;
        if sdp.mode == Mode::DomThrow {
            // `JSON_THROW(ex)`: a copy is thrown; unwinding destroys the
            // token string, `ex`, `what` and `ctx`.
            crate::bson::exc::throw_parse_error_copy(101, ex.obj.as_ptr(), self.lexer.chars_read_total);
        }
        ts.dispose();
        ex.destroy();
        false
        // what, ctx
    }

    /// The `!std::isfinite(res)` error: `out_of_range::create(406,
    /// concat("number overflow parsing '", get_token_string(), '\''), nullptr)`.
    unsafe fn overflow_error<K: ObjKind>(&mut self, sdp: &mut DomParser<K>) -> bool {
        let mut t1 = Temp::new();
        self.lexer.get_token_string(t1.0.p());
        let mut what = Temp::new();
        concat(what.0.p(), &[b"number overflow parsing '", t1.0.bytes(), b"'"]);
        let mut ex = RuntimeError::new();
        {
            let mut w = Temp::new();
            {
                let mut diag = Temp::new();
                std_string_from_bytes(diag.0.p(), b"");
                let mut ename = Temp::new();
                std_string_from_bytes(ename.0.p(), b"out_of_range");
                let mut name = Temp::new();
                Self::exception_name(ename.0.bytes(), 406, name.0.p());
                concat(w.0.p(), &[name.0.bytes(), diag.0.bytes(), what.0.bytes()]);
            }
            ex.build(s_ptr(w.0.p()));
        }
        let mut t2 = Temp::new();
        self.lexer.get_token_string(t2.0.p());
        sdp.errored = true;
        if sdp.mode == Mode::DomThrow {
            crate::bson::exc::throw_out_of_range_copy(406, ex.obj.as_ptr());
        }
        t2.dispose();
        ex.destroy();
        false
        // what, t1
    }

    unsafe fn sax_parse_internal<K: ObjKind>(&mut self, sdp: &mut DomParser<K>) -> bool {
        let mut states = VecBool::EMPTY;
        let mut skip_to_state_evaluation = false;
        loop {
            if !skip_to_state_evaluation {
                match self.last_token {
                    BEGIN_OBJECT => {
                        sdp.start(|| J::object_k::<K>());
                        if self.get_token() == END_OBJECT {
                            sdp.end();
                        } else {
                            if self.last_token != VALUE_STRING {
                                return self.parse_error(sdp, VALUE_STRING, b"object key");
                            }
                            sdp.key(s_bytes(self.lexer.token_buffer));
                            if self.get_token() != NAME_SEPARATOR {
                                return self.parse_error(sdp, NAME_SEPARATOR, b"object separator");
                            }
                            states.push(false);
                            self.get_token();
                            continue;
                        }
                    }
                    BEGIN_ARRAY => {
                        sdp.start(|| J::array());
                        if self.get_token() == END_ARRAY {
                            sdp.end();
                        } else {
                            states.push(true);
                            continue;
                        }
                    }
                    VALUE_FLOAT => {
                        let res = self.lexer.value_float;
                        if !res.is_finite() {
                            return self.overflow_error(sdp);
                        }
                        sdp.handle_value(|| J::float(res));
                    }
                    LITERAL_FALSE => {
                        sdp.handle_value(|| J::boolean(false));
                    }
                    LITERAL_NULL => {
                        sdp.handle_value(|| J::NULL);
                    }
                    LITERAL_TRUE => {
                        sdp.handle_value(|| J::boolean(true));
                    }
                    VALUE_INTEGER => {
                        let v = self.lexer.value_integer;
                        sdp.handle_value(|| J::integer(v));
                    }
                    VALUE_STRING => {
                        let s = s_bytes(self.lexer.token_buffer);
                        sdp.handle_value(|| J::string(s));
                    }
                    VALUE_UNSIGNED => {
                        let v = self.lexer.value_unsigned;
                        sdp.handle_value(|| J::unsigned(v));
                    }
                    PARSE_ERROR => return self.parse_error(sdp, UNINITIALIZED, b"value"),
                    _ => return self.parse_error(sdp, LITERAL_OR_VALUE, b"value"),
                }
            } else {
                skip_to_state_evaluation = false;
            }

            if states.is_empty() {
                return true;
            }
            if states.back() {
                if self.get_token() == VALUE_SEPARATOR {
                    self.get_token();
                    continue;
                }
                if self.last_token == END_ARRAY {
                    sdp.end();
                    states.pop();
                    skip_to_state_evaluation = true;
                    continue;
                }
                return self.parse_error(sdp, END_ARRAY, b"array");
            }
            if self.get_token() == VALUE_SEPARATOR {
                if self.get_token() != VALUE_STRING {
                    return self.parse_error(sdp, VALUE_STRING, b"object key");
                }
                sdp.key(s_bytes(self.lexer.token_buffer));
                if self.get_token() != NAME_SEPARATOR {
                    return self.parse_error(sdp, NAME_SEPARATOR, b"object separator");
                }
                self.get_token();
                continue;
            }
            if self.last_token == END_OBJECT {
                sdp.end();
                states.pop();
                skip_to_state_evaluation = true;
                continue;
            }
            return self.parse_error(sdp, END_OBJECT, b"object");
        }
    }
}

/// The parser temporary's members that own memory (`token_buffer`, then
/// `token_string`, in reverse declaration order).
struct LexerBuffers<'p, 'a>(&'p mut Parser<'a>);

impl Drop for LexerBuffers<'_, '_> {
    fn drop(&mut self) {
        unsafe {
            std_string_dispose(self.0.lexer.token_buffer);
            self.0.lexer.token_string.free();
        }
    }
}

/// `Json::parse(std::string_view(input), nullptr, false)` into `result`
/// (which must be null): a document, or `discarded` on any error.
pub(super) unsafe fn parse(input: &[u8], result: *mut J) {
    run::<StdMap>(input, result, Mode::Dom);
}

/// `basic_json<K>::parse(input)` (`Mode::DomThrow`: errors throw, and the
/// caller destroys the partial `result`) or the non-throwing parse.
pub(crate) unsafe fn parse_k<K: ObjKind>(input: &[u8], result: *mut J, mode: Mode) {
    run::<K>(input, result, mode);
}

/// `basic_json::accept(input)`
pub(crate) unsafe fn accept(input: &[u8]) -> bool {
    run::<StdMap>(input, null_mut(), Mode::Accept)
}

unsafe fn run<K: ObjKind>(input: &[u8], result: *mut J, mode: Mode) -> bool {
    let mut token_buffer = Str::uninit();
    std_string_from_bytes(token_buffer.p(), b"");
    let dp = localeconv().read();
    let decimal_point_char = if dp.is_null() { b'.' } else { *dp as u8 };
    let mut parser = Parser {
        last_token: UNINITIALIZED,
        lexer: Lexer {
            input,
            pos: 0,
            current: EOF,
            next_unget: false,
            chars_read_total: 0,
            chars_read_current_line: 0,
            lines_read: 0,
            token_string: VecChar::EMPTY,
            token_buffer: token_buffer.p(),
            error_message: b"",
            value_integer: 0,
            value_unsigned: 0,
            value_float: 0.0,
            decimal_point_char,
        },
    };
    let guard = LexerBuffers(&mut parser);
    let p = &mut *guard.0;
    p.get_token();
    let mut sdp = DomParser::<K> {
        root: result,
        ref_stack: Vector::EMPTY,
        object_element: null_mut(),
        errored: false,
        mode,
        _k: PhantomData,
    };
    let ok;
    if mode == Mode::Accept {
        // parser::sax_parse(&acceptor, strict = true)
        let r = p.sax_parse_internal(&mut sdp);
        ok = if r && p.get_token() != END_OF_INPUT { p.parse_error(&mut sdp, END_OF_INPUT, b"value") } else { r };
    } else {
        // parser::parse(true, result)
        p.sax_parse_internal(&mut sdp);
        if p.get_token() != END_OF_INPUT {
            p.parse_error(&mut sdp, END_OF_INPUT, b"value");
        }
        if sdp.errored {
            assign_k::<K>(result, J { t: super::dom::T_DISCARDED, v: 0 });
        }
        ok = !sdp.errored;
    }
    drop(sdp);
    drop(guard);
    ok
}
