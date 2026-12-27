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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::ffi::c_char;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ptr::null_mut;

use super::dom::{Json, Object};
use crate::bson::exc::{throw_out_of_range_copy, throw_parse_error_copy, utoa};
use crate::cxx::with_string;
use crate::libstdcxx::{LocalVec, StdString};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn localeconv() -> *const *const c_char;
    fn strtoull(s: *const c_char, end: *mut *mut c_char, base: i32) -> u64;
    fn strtoll(s: *const c_char, end: *mut *mut c_char, base: i32) -> i64;
    fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    safe fn __errno_location() -> *mut i32;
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

/// Makes `out`, which must be empty, the result of `concat(parts...)`: one `reserve` for all
/// the parts, then the appends.
fn concat(out: &mut StdString, parts: &[&[u8]]) {
    out.reserve(parts.iter().map(|p| p.len()).sum()); // Throws
    for p in parts {
        out.append(p);
    }
}

/// Runs `f` with `concat(parts...)`.
fn with_concat<R>(parts: &[&[u8]], f: impl FnOnce(&[u8]) -> R) -> R {
    with_string(b"", |s| {
        concat(s, parts); // Throws
        f(s.as_bytes())
    })
}

/// `strtoull` or a like function on a string. `None` if it sets `errno`.
fn convert<T>(s: &StdString, f: unsafe extern "C" fn(*const c_char, *mut *mut c_char, i32) -> T) -> Option<T> {
    let errno = __errno_location();
    // SAFETY: `errno` is that of this thread. A string has a NUL after its last byte.
    unsafe {
        *errno = 0;
        let value = f(s.as_bytes().as_ptr().cast(), null_mut(), 10);
        (*errno == 0).then_some(value)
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
    /// These two are outside of the lexer, because a string must stay in place.
    token_string: &'a mut LocalVec<u8>,
    token_buffer: &'a mut StdString,
    error_message: &'static [u8],
    value_integer: i64,
    value_unsigned: u64,
    value_float: f64,
    decimal_point_char: u8,
}

impl Lexer<'_> {
    fn get(&mut self) -> i32 {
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
            self.token_string.push(c); // Throws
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
            self.token_string.pop();
        }
    }

    fn add(&mut self, c: i32) {
        self.token_buffer.push(c as u8); // Throws
    }

    fn reset(&mut self) {
        self.token_buffer.clear();
        self.token_string.clear();
        let c = self.current as u8;
        self.token_string.push(c); // Throws
    }

    /// Appends the result of `get_token_string()` to `out`, which must be empty.
    fn get_token_string(&self, out: &mut StdString) {
        for &c in self.token_string.iter() {
            if c <= 0x1f {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                let cs = [b'<', b'U', b'+', b'0', b'0', HEX[(c >> 4) as usize], HEX[(c & 15) as usize], b'>'];
                out.append(&cs); // Throws
            } else {
                out.push(c); // Throws
            }
        }
    }

    fn get_codepoint(&mut self) -> i32 {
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

    fn next_byte_in_range(&mut self, ranges: &[i32]) -> bool {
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

    fn scan_string(&mut self) -> Tok {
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
                                        self.error_message = NO_LOW_SURROGATE;
                                        return PARSE_ERROR;
                                    }
                                } else {
                                    self.error_message = NO_LOW_SURROGATE;
                                    return PARSE_ERROR;
                                }
                            } else if (0xDC00..=0xDFFF).contains(&codepoint1) {
                                self.error_message = NO_HIGH_SURROGATE;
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

    fn scan_number(&mut self) -> Tok {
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
        if number_type == VALUE_UNSIGNED {
            if let Some(x) = convert(self.token_buffer, strtoull) {
                self.value_unsigned = x;
                return VALUE_UNSIGNED;
            }
        } else if number_type == VALUE_INTEGER {
            if let Some(x) = convert(self.token_buffer, strtoll) {
                self.value_integer = x;
                return VALUE_INTEGER;
            }
        }
        // SAFETY: a string has a NUL after its last byte.
        self.value_float = unsafe { strtod(self.token_buffer.as_bytes().as_ptr().cast(), null_mut()) };
        VALUE_FLOAT
    }

    fn scan_literal(&mut self, text: &[u8], ret: Tok) -> Tok {
        for &want in &text[1..] {
            // to_char_type(get()): EOF reads as 0xFF, which no literal has.
            if self.get() as u8 != want {
                self.error_message = b"invalid literal";
                return PARSE_ERROR;
            }
        }
        ret
    }

    fn skip_bom(&mut self) -> bool {
        if self.get() == 0xEF {
            return self.get() == 0xBB && self.get() == 0xBF;
        }
        self.unget();
        true
    }

    fn scan(&mut self) -> Tok {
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

const NO_LOW_SURROGATE: &[u8] = b"invalid string: surrogate U+D800..U+DBFF must be followed by U+DC00..U+DFFF";
const NO_HIGH_SURROGATE: &[u8] = b"invalid string: surrogate U+DC00..U+DFFF must follow U+D800..U+DBFF";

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
// json_sax_dom_parser and json_sax_acceptor
// ---------------------------------------------------------------------------

/// What gets the events of a parse.
trait Sax {
    type Object: Object;
    /// A scalar, which `make` makes.
    fn value(&mut self, make: impl FnOnce() -> Json<Self::Object>);
    /// The start of a container, which `make` makes.
    fn start(&mut self, make: impl FnOnce() -> Json<Self::Object>);
    fn key(&mut self, key: &[u8]);
    /// The end of the last container that started.
    fn end(&mut self);
    fn error(&mut self, error: Error);
}

/// An exception of the JSON library.
enum Error<'a> {
    /// `parse_error`, with the position.
    Parse(&'a RuntimeError, usize),
    /// `out_of_range`.
    OutOfRange(&'a RuntimeError),
}

/// Makes a document. As in C++, it has pointers to values that it can still add to. No value
/// is added to a container while a child of it is open, so those values stay in place.
struct DomParser<'a, M: Object> {
    root: *mut Json<M>,
    /// The open containers.
    ref_stack: LocalVec<*mut Json<M>>,
    /// Where the value of the last key goes.
    object_element: *mut Json<M>,
    errored: bool,
    allow_exceptions: bool,
    _root: PhantomData<&'a mut Json<M>>,
}

impl<'a, M: Object> DomParser<'a, M> {
    fn new(root: &'a mut Json<M>, allow_exceptions: bool) -> Self {
        DomParser {
            root,
            ref_stack: LocalVec::new(),
            object_element: null_mut(),
            errored: false,
            allow_exceptions,
            _root: PhantomData,
        }
    }

    /// The container that is open.
    fn top(&mut self) -> Option<&mut Json<M>> {
        // SAFETY: the pointers are to values in the document, which this struct borrows. The
        // result borrows this struct.
        self.ref_stack.last().map(|&top| unsafe { &mut *top })
    }

    fn handle_value(&mut self, make: impl FnOnce() -> Json<M>) -> *mut Json<M> {
        let place = match self.top() {
            None => self.root,
            Some(Json::Array(elements)) => return elements.emplace_back(make), // Throws
            // The parser gives a key before each value in an object.
            Some(_) => self.object_element,
        };
        // SAFETY: as in `top`.
        unsafe { *place = make() }; // Throws
        place
    }
}

impl<M: Object> Sax for DomParser<'_, M> {
    type Object = M;

    fn value(&mut self, make: impl FnOnce() -> Json<M>) {
        self.handle_value(make); // Throws
    }

    fn start(&mut self, make: impl FnOnce() -> Json<M>) {
        let container = self.handle_value(make); // Throws
        self.ref_stack.push(container); // Throws
    }

    fn key(&mut self, key: &[u8]) {
        if let Some(Json::Object(members)) = self.top() {
            self.object_element = members.index(key); // Throws
        }
    }

    fn end(&mut self) {
        self.ref_stack.pop();
    }

    fn error(&mut self, error: Error) {
        self.errored = true;
        if self.allow_exceptions {
            // SAFETY: the errors are constructed.
            unsafe {
                match error {
                    Error::Parse(what, pos) => throw_parse_error_copy(101, what.as_ptr(), pos),
                    Error::OutOfRange(what) => throw_out_of_range_copy(406, what.as_ptr()),
                }
            }
        }
    }
}

/// Makes nothing.
struct Acceptor<M>(PhantomData<M>);

impl<M: Object> Sax for Acceptor<M> {
    type Object = M;
    fn value(&mut self, _make: impl FnOnce() -> Json<M>) {}
    fn start(&mut self, _make: impl FnOnce() -> Json<M>) {}
    fn key(&mut self, _key: &[u8]) {}
    fn end(&mut self) {}
    fn error(&mut self, _error: Error) {}
}

// ---------------------------------------------------------------------------
// parser
// ---------------------------------------------------------------------------

/// `std::vector<bool>`. A full one gets a new buffer for double the bits, in whole words.
struct BoolVec {
    words: LocalVec<u64>,
    len: usize,
}

impl BoolVec {
    const fn new() -> Self {
        BoolVec { words: LocalVec::new(), len: 0 }
    }

    fn push(&mut self, bit: bool) {
        let (word, mask) = (self.len / 64, 1 << (self.len % 64));
        if word == self.words.len() {
            let words = (self.len + self.len.max(1)).div_ceil(64);
            self.words.reserve(words); // Throws
            for _ in word..words {
                self.words.push(0);
            }
        }
        if bit {
            self.words[word] |= mask;
        } else {
            self.words[word] &= !mask;
        }
        self.len += 1;
    }

    fn last(&self) -> bool {
        let last = self.len - 1;
        self.words[last / 64] & (1 << (last % 64)) != 0
    }

    fn pop(&mut self) {
        self.len -= 1;
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }
}

struct Parser<'a> {
    last_token: Tok,
    lexer: Lexer<'a>,
}

/// A `std::runtime_error`, which each exception of the JSON library has. It is made by
/// libstdc++, because its message is a string with a reference count.
struct RuntimeError(MaybeUninit<[u64; 2]>);

impl RuntimeError {
    fn new(what: &StdString) -> Self {
        let mut error = RuntimeError(MaybeUninit::uninit());
        // SAFETY: there is room for the object, which does not point to itself. A string has a
        // NUL after its last byte.
        unsafe { runtime_error_c1(error.0.as_mut_ptr().cast(), what.as_bytes().as_ptr()) }; // Throws
        error
    }

    fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr().cast()
    }
}

impl Drop for RuntimeError {
    fn drop(&mut self) {
        // SAFETY: the object is constructed.
        unsafe { runtime_error_d1(self.0.as_mut_ptr().cast()) }
    }
}

impl Parser<'_> {
    fn get_token(&mut self) -> Tok {
        self.last_token = self.lexer.scan();
        self.last_token
    }

    /// Appends the result of `exception_message(expected, context)` to `out`, which must be
    /// empty.
    fn exception_message(&self, expected: Tok, context: &[u8], out: &mut StdString) {
        out.append(b"syntax error ");
        if !context.is_empty() {
            with_concat(&[b"while parsing ", context, b" "], |s| out.append(s)); // Throws
        }
        out.append(b"- "); // Throws
        if self.last_token == PARSE_ERROR {
            with_string(b"", |token| {
                self.lexer.get_token_string(token); // Throws
                let parts = [self.lexer.error_message, b"; last read: '", token.as_bytes(), b"'"];
                with_concat(&parts, |s| out.append(s)); // Throws
            });
        } else {
            with_concat(&[b"unexpected ", token_type_name(self.last_token)], |s| out.append(s)); // Throws
        }
        if expected != UNINITIALIZED {
            with_concat(&[b"; expected ", token_type_name(expected)], |s| out.append(s)); // Throws
        }
    }

    /// Runs `f` with `exception::name(ename, id)`.
    fn with_exception_name(ename: &[u8], id: u64, f: impl FnOnce(&[u8])) {
        with_string(ename, |ename| {
            let mut buf = [0; 20];
            let parts = [b"[json.exception.", ename.as_bytes(), b".", utoa(id, &mut buf), b"] "];
            with_concat(&parts, f); // Throws
        })
    }

    /// Runs `f` with `position_string(pos)`.
    fn with_position(&self, f: impl FnOnce(&[u8])) {
        let (mut line, mut column) = ([0; 20], [0; 20]);
        let line = utoa(self.lexer.lines_read as u64 + 1, &mut line);
        let column = utoa(self.lexer.chars_read_current_line as u64, &mut column);
        with_concat(&[b" at line ", line, b", column ", column], f) // Throws
    }

    /// `sax->parse_error(pos, get_token_string(), parse_error::create(101, pos,
    /// exception_message(expected, context), nullptr))`. Returns false.
    ///
    /// GCC makes the arguments from right to left. The string of `diagnostics(nullptr)` is
    /// left out here, because an empty string allocates nothing.
    fn parse_error(&self, sax: &mut impl Sax, expected: Tok, context: &[u8]) -> bool {
        // C++ makes a string of `context` too.
        with_string(context, |context| {
            with_string(b"", |message| {
                self.exception_message(expected, context.as_bytes(), message); // Throws
                let error = with_string(b"", |what| {
                    self.with_position(|pos| {
                        Self::with_exception_name(b"parse_error", 101, |name| {
                            concat(what, &[name, b"parse error", pos, b": ", message.as_bytes()]); // Throws
                        })
                    });
                    RuntimeError::new(what) // Throws
                });
                self.report(sax, Error::Parse(&error, self.lexer.chars_read_total)); // Throws
            })
        });
        false
    }

    /// The error for a number that is not finite: `out_of_range::create(406,
    /// concat("number overflow parsing '", get_token_string(), '\''), nullptr)`. Returns false.
    fn overflow_error(&self, sax: &mut impl Sax) -> bool {
        with_string(b"", |token| {
            self.lexer.get_token_string(token); // Throws
            with_concat(&[b"number overflow parsing '", token.as_bytes(), b"'"], |message| {
                let error = with_string(b"", |what| {
                    Self::with_exception_name(b"out_of_range", 406, |name| concat(what, &[name, message])); // Throws
                    RuntimeError::new(what) // Throws
                });
                self.report(sax, Error::OutOfRange(&error)); // Throws
            })
        });
        false
    }

    /// Passes an error on. C++ makes a string of the last token for that call.
    fn report(&self, sax: &mut impl Sax, error: Error) {
        with_string(b"", |token| {
            self.lexer.get_token_string(token); // Throws
            sax.error(error); // Throws
        })
    }

    fn sax_parse_internal(&mut self, sax: &mut impl Sax) -> bool {
        let mut states = BoolVec::new();
        let mut skip_to_state_evaluation = false;
        loop {
            if !skip_to_state_evaluation {
                match self.last_token {
                    BEGIN_OBJECT => {
                        sax.start(Json::object);
                        if self.get_token() == END_OBJECT {
                            sax.end();
                        } else {
                            if self.last_token != VALUE_STRING {
                                return self.parse_error(sax, VALUE_STRING, b"object key");
                            }
                            sax.key(self.lexer.token_buffer.as_bytes());
                            if self.get_token() != NAME_SEPARATOR {
                                return self.parse_error(sax, NAME_SEPARATOR, b"object separator");
                            }
                            states.push(false);
                            self.get_token();
                            continue;
                        }
                    }
                    BEGIN_ARRAY => {
                        sax.start(Json::array);
                        if self.get_token() == END_ARRAY {
                            sax.end();
                        } else {
                            states.push(true);
                            continue;
                        }
                    }
                    VALUE_FLOAT => {
                        let res = self.lexer.value_float;
                        if !res.is_finite() {
                            return self.overflow_error(sax);
                        }
                        sax.value(|| Json::Float(res));
                    }
                    LITERAL_FALSE => {
                        sax.value(|| Json::Boolean(false));
                    }
                    LITERAL_NULL => {
                        sax.value(|| Json::Null);
                    }
                    LITERAL_TRUE => {
                        sax.value(|| Json::Boolean(true));
                    }
                    VALUE_INTEGER => {
                        let v = self.lexer.value_integer;
                        sax.value(|| Json::Integer(v));
                    }
                    VALUE_STRING => {
                        let s = self.lexer.token_buffer.as_bytes();
                        sax.value(|| Json::string(s));
                    }
                    VALUE_UNSIGNED => {
                        let v = self.lexer.value_unsigned;
                        sax.value(|| Json::Unsigned(v));
                    }
                    PARSE_ERROR => return self.parse_error(sax, UNINITIALIZED, b"value"),
                    _ => return self.parse_error(sax, LITERAL_OR_VALUE, b"value"),
                }
            } else {
                skip_to_state_evaluation = false;
            }

            if states.is_empty() {
                return true;
            }
            if states.last() {
                if self.get_token() == VALUE_SEPARATOR {
                    self.get_token();
                    continue;
                }
                if self.last_token == END_ARRAY {
                    sax.end();
                    states.pop();
                    skip_to_state_evaluation = true;
                    continue;
                }
                return self.parse_error(sax, END_ARRAY, b"array");
            }
            if self.get_token() == VALUE_SEPARATOR {
                if self.get_token() != VALUE_STRING {
                    return self.parse_error(sax, VALUE_STRING, b"object key");
                }
                sax.key(self.lexer.token_buffer.as_bytes());
                if self.get_token() != NAME_SEPARATOR {
                    return self.parse_error(sax, NAME_SEPARATOR, b"object separator");
                }
                self.get_token();
                continue;
            }
            if self.last_token == END_OBJECT {
                sax.end();
                states.pop();
                skip_to_state_evaluation = true;
                continue;
            }
            return self.parse_error(sax, END_OBJECT, b"object");
        }
    }
}

/// `parser::parse(true, result)`. After an error, the result is `Discarded`, or this throws if
/// `allow_exceptions` is set.
pub(crate) fn parse<M: Object>(input: &[u8], allow_exceptions: bool) -> Json<M> {
    let mut result = Json::Null;
    with_parser(input, |parser| {
        let mut sax = DomParser::new(&mut result, allow_exceptions);
        parser.sax_parse_internal(&mut sax); // Throws
        if parser.get_token() != END_OF_INPUT {
            parser.parse_error(&mut sax, END_OF_INPUT, b"value"); // Throws
        }
        if sax.errored {
            // SAFETY: the parser borrows the root. Its other pointers are not used again.
            unsafe { *sax.root = Json::Discarded };
        }
    });
    result
}

/// `basic_json::accept(input)`: `parser::sax_parse(&acceptor, true)`.
pub(crate) fn accept<M: Object>(input: &[u8]) -> bool {
    with_parser(input, |parser| {
        let mut sax = Acceptor::<M>(PhantomData);
        parser.sax_parse_internal(&mut sax)
            && (parser.get_token() == END_OF_INPUT || parser.parse_error(&mut sax, END_OF_INPUT, b"value"))
    })
}

/// Runs `f` with a parser that has the first token.
fn with_parser<R>(input: &[u8], f: impl FnOnce(&mut Parser) -> R) -> R {
    // SAFETY: the result of `localeconv` starts with a pointer to the decimal point, a C string.
    let decimal_point_char = unsafe {
        let decimal_point = localeconv().read();
        if decimal_point.is_null() { b'.' } else { *decimal_point as u8 }
    };
    // C++ destroys `token_buffer` first.
    let mut token_string = LocalVec::new();
    with_string(b"", |token_buffer| {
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
                token_string: &mut token_string,
                token_buffer,
                error_message: b"",
                value_integer: 0,
                value_unsigned: 0,
                value_float: 0.0,
                decimal_point_char,
            },
        };
        parser.get_token(); // Throws
        f(&mut parser)
    })
}
