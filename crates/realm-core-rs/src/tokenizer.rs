//! Port of `realm/tokenizer.cpp`: the full-text-search tokenizer.
//!
//! `Tokenizer` keeps its text as a `std::string_view` plus three cursors and
//! writes the current token, lower-cased and with Latin-1 diacritics removed,
//! into a 64-byte buffer. `get_all_tokens`, `get_search_tokens` and
//! `get_token_info` build libstdc++ containers (`std::set<std::string>`,
//! `std::map<std::string, TokenInfo>`, `std::vector`) that the C++ caller
//! (index_string.cpp) owns and destroys afterwards, so they are built here
//! in libstdc++'s exact representation: red-black tree nodes from
//! `operator new`, balanced by libstdc++'s own `_Rb_tree_insert_and_rebalance`,
//! with the insert-position, hint and copy algorithms of GCC 13's
//! `stl_tree.h`. Allocation sizes and their order follow the C++ too
//! (vector growth, string capacities, node sizes), because the allocation
//! sequence can reach a `.realm` file through recycled heap bytes.
//!
//! `reset` and `next` are virtual and are called through the vtable, as the
//! C++ does (it devirtualises `reset` only speculatively).
//!
//! On a C++ exception (`InvalidArgument` from `get_search_tokens`, or one from
//! an overriding `next`/`reset`, or `bad_alloc`) the guards below release what
//! the C++ would destroy while unwinding: the partly built result, the local
//! containers and temporaries, in reverse construction order.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, MaybeUninit};
use core::ops::{Deref, DerefMut};
use core::ptr::null_mut;

use crate::abi::layout as L;
use crate::abi::vtable::address_point;
pub use crate::abi::vtable::Slot;
use crate::cxx::{operator_delete, operator_new, PendingException, StdStringObj};
use crate::exceptions::invalid_argument_msg_c1 as invalid_argument_ctor;
use crate::libstdcxx::{LocalVec, StdString, StdVec};
use crate::rb_tree::{RbTree, StringSet, TreeGuard};
use crate::serializer::string_push_back;
use crate::types::StringView;

unsafe extern "C" {
    safe fn isspace(c: i32) -> i32;
    #[link_name = "_ZTIN5realm15InvalidArgumentE"]
    static TYPEINFO_INVALID_ARGUMENT: u8;
    #[link_name = "_ZN5realm15InvalidArgumentD1Ev"]
    fn invalid_argument_dtor(this: *mut u8);
    #[link_name = "_ZTVN10__cxxabiv117__class_type_infoE"]
    static CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
    static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
    fn __cxa_pure_virtual();
}

/// The virtual functions of a `Tokenizer`.
#[repr(C)]
struct TokenizerMethods {
    complete_destructor: unsafe extern "C" fn(*mut Tokenizer),
    deleting_destructor: unsafe extern "C" fn(*mut Tokenizer),
    reset: unsafe extern "C-unwind" fn(*mut Tokenizer, StringView) -> *mut Tokenizer,
    next: unsafe extern "C-unwind" fn(*mut Tokenizer) -> bool,
}

/// A C++ `Tokenizer`.
///
/// It points into the text of the last `reset`, which must stay readable while the
/// tokenizer is used. So must the byte after it, which `next` reads when the text ends
/// inside a character.
#[repr(C)]
pub struct Tokenizer {
    methods: *const TokenizerMethods,
    text: StringView,
    start_pos: *const u8,
    cur_pos: *const u8,
    end_pos: *const u8,
    /// The length of the token in `buffer`.
    size: usize,
    range: TokenRange,
    buffer: [u8; L::Tokenizer_s_buffer_size],
}

/// `TokenRange`: where the token starts and ends in the text.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TokenRange {
    start: u32,
    end: u32,
}

/// `TokenInfo`.
#[repr(C)]
pub struct TokenInfo {
    weight: f64,
    frequency: f64,
    positions: StdVec<u32>,
    ranges: StdVec<TokenRange>,
}

/// An element of a `TokenInfoMap`.
#[repr(C)]
pub struct TokenEntry {
    token: StdString,
    info: TokenInfo,
}

/// `std::map<std::string, TokenInfo>`.
pub type TokenInfoMap = RbTree<TokenEntry>;

/// The result of `get_search_tokens`: a pair of `std::set<std::string>`.
#[repr(C)]
pub struct SearchTokens {
    pub(crate) includes: StringSet,
    pub(crate) excludes: StringSet,
}

const _: () = {
    assert!(size_of::<Tokenizer>() == L::Tokenizer_SIZE);
    assert!(offset_of!(Tokenizer, text) == L::Tokenizer_m_text);
    assert!(offset_of!(Tokenizer, start_pos) == L::Tokenizer_m_start_pos);
    assert!(offset_of!(Tokenizer, cur_pos) == L::Tokenizer_m_cur_pos);
    assert!(offset_of!(Tokenizer, end_pos) == L::Tokenizer_m_end_pos);
    assert!(offset_of!(Tokenizer, size) == L::Tokenizer_m_size);
    assert!(offset_of!(Tokenizer, range) + offset_of!(TokenRange, start) == L::Tokenizer_m_start);
    assert!(offset_of!(Tokenizer, range) + offset_of!(TokenRange, end) == L::Tokenizer_m_end);
    assert!(offset_of!(Tokenizer, buffer) == L::Tokenizer_m_buffer);
    assert!(size_of::<TokenInfo>() == L::TokenInfo_SIZE);
    assert!(offset_of!(TokenInfo, weight) == L::TokenInfo_weight);
    assert!(offset_of!(TokenInfo, frequency) == L::TokenInfo_frequency);
    assert!(offset_of!(TokenInfo, positions) == L::TokenInfo_positions);
    assert!(offset_of!(TokenInfo, ranges) == L::TokenInfo_ranges);
    assert!(offset_of!(TokenEntry, info) == L::PairStringTokenInfo_second);
    assert!(size_of::<TokenEntry>() == L::RbNodeTokenInfo_SIZE - L::RbNode_value);
    assert!(size_of::<StdString>() == L::RbNodeString_SIZE - L::RbNode_value);
    assert!(offset_of!(SearchTokens, excludes) == L::StdPairSets_second);
    assert!(size_of::<StringSet>() == L::StdSet_SIZE && size_of::<TokenInfoMap>() == L::StdMap_SIZE);
};

// --- RTTI and vtables (tokenizer.o is the only object that emits them) ---

#[export_name = "_ZTSN5realm9TokenizerE"]
pub static TS_TOKENIZER: [u8; 19] = *b"N5realm9TokenizerE\0";
#[export_name = "_ZTSN5realm16DefaultTokenizerE"]
pub static TS_DEFAULT_TOKENIZER: [u8; 27] = *b"N5realm16DefaultTokenizerE\0";

#[export_name = "_ZTIN5realm9TokenizerE"]
pub static TI_TOKENIZER: [Slot; 2] = [
    Slot((&raw const CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_TOKENIZER.as_ptr()),
];

#[export_name = "_ZTIN5realm16DefaultTokenizerE"]
pub static TI_DEFAULT_TOKENIZER: [Slot; 3] = [
    Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
    Slot(TS_DEFAULT_TOKENIZER.as_ptr()),
    Slot(TI_TOKENIZER.as_ptr().cast()),
];

/// The abstract class's vtable: GCC leaves its destructor slots null.
#[export_name = "_ZTVN5realm9TokenizerE"]
pub static TOKENIZER_VTABLE: [Slot; 6] = [
    Slot(core::ptr::null()),
    Slot(TI_TOKENIZER.as_ptr().cast()),
    Slot(core::ptr::null()),
    Slot(core::ptr::null()),
    Slot(tokenizer_reset as *const u8),
    Slot(__cxa_pure_virtual as *const u8),
];

/// offset-to-top, typeinfo, D1, D0, `reset`, `next`.
#[export_name = "_ZTVN5realm16DefaultTokenizerE"]
pub static DEFAULT_TOKENIZER_VTABLE: [Slot; 6] = [
    Slot(core::ptr::null()),
    Slot(TI_DEFAULT_TOKENIZER.as_ptr().cast()),
    Slot(default_tokenizer_d1 as *const u8),
    Slot(default_tokenizer_d0 as *const u8),
    Slot(tokenizer_reset as *const u8),
    Slot(default_tokenizer_next as *const u8),
];

/// The destructors do nothing: a tokenizer owns no memory.
///
/// # Safety
/// None.
#[export_name = "_ZN5realm9TokenizerD2Ev"]
pub unsafe extern "C" fn tokenizer_d2(_this: *mut Tokenizer) {}

/// As [`tokenizer_d2`].
///
/// # Safety
/// None.
#[export_name = "_ZN5realm9TokenizerD1Ev"]
pub unsafe extern "C" fn tokenizer_d1(_this: *mut Tokenizer) {}

/// The deleting destructor.
///
/// # Safety
/// `this` must be from `operator new`, and is not used again.
#[export_name = "_ZN5realm9TokenizerD0Ev"]
pub unsafe extern "C" fn tokenizer_d0(this: *mut Tokenizer) {
    // SAFETY: same contract.
    unsafe { operator_delete(this.cast(), size_of::<Tokenizer>()) }
}

/// As [`tokenizer_d2`].
///
/// # Safety
/// None.
#[export_name = "_ZN5realm16DefaultTokenizerD2Ev"]
pub unsafe extern "C" fn default_tokenizer_d2(_this: *mut Tokenizer) {}

/// As [`tokenizer_d2`].
///
/// # Safety
/// None.
#[export_name = "_ZN5realm16DefaultTokenizerD1Ev"]
pub unsafe extern "C" fn default_tokenizer_d1(_this: *mut Tokenizer) {}

/// The deleting destructor.
///
/// # Safety
/// As for [`tokenizer_d0`].
#[export_name = "_ZN5realm16DefaultTokenizerD0Ev"]
pub unsafe extern "C" fn default_tokenizer_d0(this: *mut Tokenizer) {
    // SAFETY: same contract. A `DefaultTokenizer` has the size of its base.
    unsafe { tokenizer_d0(this) }
}

/// `std::unique_ptr<Tokenizer> Tokenizer::get_instance()`:
/// `make_unique<DefaultTokenizer>()` value-initialises, so the object is
/// zeroed before its vptr is set.
///
/// # Safety
/// `out` must be writable.
#[export_name = "_ZN5realm9Tokenizer12get_instanceEv"]
pub unsafe extern "C-unwind" fn tokenizer_get_instance(out: *mut *mut Tokenizer) -> *mut *mut Tokenizer {
    // SAFETY: the storage has the size of a tokenizer, for which zero is a valid value.
    unsafe {
        let this = operator_new(size_of::<Tokenizer>()).cast::<Tokenizer>(); // Throws
        this.write_bytes(0, 1);
        (*this).methods = address_point(&DEFAULT_TOKENIZER_VTABLE).cast();
        out.write(this);
    }
    out
}

/// A `std::unique_ptr<Tokenizer>`, which is not null.
pub(crate) struct TokenizerPtr(*mut Tokenizer);

impl TokenizerPtr {
    /// `Tokenizer::get_instance()`.
    pub(crate) fn get_instance() -> Self {
        let mut this = null_mut();
        // SAFETY: `this` is writable.
        unsafe { tokenizer_get_instance(&mut this) }; // Throws
        TokenizerPtr(this)
    }
}

impl Deref for TokenizerPtr {
    type Target = Tokenizer;
    fn deref(&self) -> &Tokenizer {
        // SAFETY: the pointer owns a tokenizer.
        unsafe { &*self.0 }
    }
}

impl DerefMut for TokenizerPtr {
    fn deref_mut(&mut self) -> &mut Tokenizer {
        // SAFETY: the pointer owns a tokenizer.
        unsafe { &mut *self.0 }
    }
}

impl Drop for TokenizerPtr {
    fn drop(&mut self) {
        // SAFETY: the pointer owns a tokenizer, which is not used again.
        unsafe { ((*self.methods).deleting_destructor)(self.0) }
    }
}

impl Tokenizer {
    /// `get_token()`.
    fn token(&self) -> &[u8] {
        &self.buffer[..self.size]
    }

    /// `reset(text)`, which is virtual.
    ///
    /// # Safety
    /// `text`, and the byte after it, must stay readable while the tokenizer is used, or
    /// until the next `reset`.
    pub(crate) unsafe fn reset(&mut self, text: &[u8]) {
        // SAFETY: the methods are those of the class. The rest is the same contract.
        unsafe { ((*self.methods).reset)(self, StringView { len: text.len(), data: text.as_ptr() }) }; // Throws
    }

    /// `next()`, which is virtual: finds the next token. Returns false at the end.
    fn next(&mut self) -> bool {
        // SAFETY: the methods are those of the class, and the text is readable.
        unsafe { ((*self.methods).next)(self) } // Throws
    }

    /// The text that is left. After this, there is none.
    fn take_rest<'a>(&mut self) -> &'a [u8] {
        let start = core::mem::replace(&mut self.cur_pos, self.end_pos);
        let len = self.end_pos as usize - start as usize;
        if len == 0 {
            return &[];
        }
        // SAFETY: the text is readable, also after the next `reset`: the caller of the
        // function that uses this keeps it.
        unsafe { core::slice::from_raw_parts(start, len) }
    }
}

/// `Tokenizer& Tokenizer::reset(std::string_view text)`.
///
/// # Safety
/// `this` must be a tokenizer. The text is as for [`Tokenizer`].
#[export_name = "_ZN5realm9Tokenizer5resetESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C" fn tokenizer_reset(this: *mut Tokenizer, text: StringView) -> *mut Tokenizer {
    // SAFETY: same contract.
    let tokenizer = unsafe { &mut *this };
    tokenizer.text = text;
    tokenizer.start_pos = text.data;
    tokenizer.cur_pos = text.data;
    tokenizer.end_pos = text.data.wrapping_add(text.len);
    this
}

/// Latin-1 Supplement letters (U+00C0..U+00FF, indexed by the low six bits)
/// to their lowercase form with diacritics removed; 0 = drop the character.
static UTF8_MAP: [u8; 64] = [
    0x61, 0x61, 0x61, 0x61, 0x61, 0xe5, 0xe6, 0x63, 0x65, 0x65, 0x65, 0x65, 0x69, 0x69, 0x69, 0x69, //
    0xf0, 0x6e, 0x6f, 0x6f, 0x6f, 0x6f, 0x6f, 0x0, 0xf8, 0x75, 0x75, 0x75, 0x75, 0x79, 0xfe, 0xdf, //
    0x61, 0x61, 0x61, 0x61, 0x61, 0xe5, 0xe6, 0x63, 0x65, 0x65, 0x65, 0x65, 0x69, 0x69, 0x69, 0x69, //
    0xf0, 0x6e, 0x6f, 0x6f, 0x6f, 0x6f, 0x6f, 0x0, 0xf8, 0x75, 0x75, 0x75, 0x75, 0x79, 0xfe, 0xff,
];

/// The token that `next` builds. Characters that do not fit are left out.
struct TokenBuffer<'a> {
    buffer: &'a mut [u8; L::Tokenizer_s_buffer_size],
    size: usize,
}

impl TokenBuffer<'_> {
    fn push(&mut self, character: &[u8]) {
        if let Some(space) = self.buffer.get_mut(self.size..self.size + character.len()) {
            space.copy_from_slice(character);
            self.size += character.len();
        }
    }

    /// Adds a character of two bytes, given as a code point, if it is a Latin-1 letter.
    fn push_latin1(&mut self, c: u32) -> bool {
        let is_letter = (0xC0..0xFF).contains(&c);
        if is_letter {
            match UTF8_MAP[(c & 0x3F) as usize] {
                0 => {}
                ascii @ ..0x80 => self.push(&[ascii]),
                c => self.push(&[(c >> 6) | 0xC0, (c & 0x3F) | 0x80]),
            }
        }
        is_letter
    }
}

/// `bool DefaultTokenizer::next()`. The position is compared with `<` and can
/// step past the end on a truncated multi-byte sequence, exactly as in the
/// C++, which also reads the byte after a trailing 2-byte lead byte.
///
/// # Safety
/// `this` must be a tokenizer with a readable text.
#[export_name = "_ZN5realm16DefaultTokenizer4nextEv"]
pub unsafe extern "C" fn default_tokenizer_next(this: *mut Tokenizer) -> bool {
    #[derive(PartialEq)]
    enum State {
        Searching,
        Building,
        Finished,
    }
    // SAFETY: same contract.
    let tokenizer = unsafe { &mut *this };
    let text = tokenizer.start_pos;
    let len = tokenizer.end_pos as usize - text as usize;
    // SAFETY: called only for positions in the text and the one after it.
    let byte = |pos: usize| unsafe { *text.add(pos) };
    let mut pos = tokenizer.cur_pos as usize - text as usize;
    let mut token = TokenBuffer { buffer: &mut tokenizer.buffer, size: 0 };
    let mut state = State::Searching;
    while pos < len && state != State::Finished {
        let is_alnum = match byte(pos) {
            c if c.is_ascii_alphanumeric() => {
                token.push(&[c.to_ascii_lowercase()]);
                true
            }
            c if c & 0xE0 == 0xC0 => {
                pos += 1;
                token.push_latin1(u32::from(c & 0x1F) << 6 | u32::from(byte(pos) & 0x3F))
            }
            c if c & 0xF0 == 0xE0 => {
                pos += 2;
                false
            }
            c if c & 0xF8 == 0xF0 => {
                pos += 3;
                false
            }
            _ => false,
        };
        match (is_alnum, &state) {
            (true, State::Searching) => {
                tokenizer.range.start = pos as u32;
                state = State::Building;
            }
            (false, State::Building) => {
                tokenizer.range.end = pos as u32;
                state = State::Finished;
            }
            _ => {}
        }
        pos += 1;
    }
    tokenizer.size = token.size;
    tokenizer.cur_pos = text.wrapping_add(pos);
    state != State::Searching
}

/// `std::set<std::string> Tokenizer::get_all_tokens()`.
///
/// # Safety
/// `out` must be writable, and `this` a tokenizer with a readable text.
#[export_name = "_ZN5realm9Tokenizer14get_all_tokensB5cxx11Ev"]
pub unsafe extern "C-unwind" fn tokenizer_get_all_tokens(out: *mut StringSet, this: *mut Tokenizer) -> *mut StringSet {
    // SAFETY: same contract. The set is constructed.
    unsafe {
        let tokenizer = &mut *this;
        let tokens = TreeGuard::new(out, StdString::destroy);
        while tokenizer.next() {
            StringSet::emplace_string(out, tokenizer.token()); // Throws
        }
        tokens.release();
    }
    out
}

/// `throw InvalidArgument(msg)` with the message built after the exception
/// object is allocated.
///
/// # Safety
/// `build` must construct a `std::string` at its argument.
#[cold]
pub(crate) unsafe fn throw_invalid_argument_built(build: impl FnOnce(*mut u8)) -> ! {
    let exception = PendingException::new(L::InvalidArgument_SIZE);
    let mut message = StdStringObj::new();
    // SAFETY: same contract. The exception is constructed in storage of its size.
    unsafe {
        message.construct(build); // Throws
        let bytes = message.string().as_bytes();
        invalid_argument_ctor(exception.ptr(), bytes.len(), bytes.as_ptr()); // Throws
        message.destroy();
        exception.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
    }
}

/// `throw InvalidArgument(message)`.
#[cold]
pub(crate) fn throw_invalid_argument(message: &[u8]) -> ! {
    let exception = PendingException::new(L::InvalidArgument_SIZE);
    // SAFETY: the exception is constructed in storage of its size.
    unsafe {
        invalid_argument_ctor(exception.ptr(), message.len(), message.as_ptr()); // Throws
        exception.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
    }
}

const NON_ALNUM: &[u8] = b"Non alphanumeric characters not allowed inside search word";

/// `std::pair<std::set<std::string>, std::set<std::string>>
/// Tokenizer::get_search_tokens()`: splits the text at white space; a word
/// starting with `-` is an exclusion. Each word must be a single token; a
/// trailing `*` on an inclusion is kept.
///
/// # Safety
/// `out` must be writable, and `this` a tokenizer with a readable text.
#[export_name = "_ZN5realm9Tokenizer17get_search_tokensB5cxx11Ev"]
pub unsafe extern "C-unwind" fn tokenizer_get_search_tokens(
    out: *mut SearchTokens,
    this: *mut Tokenizer,
) -> *mut SearchTokens {
    // SAFETY: same contract. No other reference to the tokenizer is used below.
    let tokenizer = unsafe { &mut *this };
    let mut incl = LocalVec::<&[u8]>::new();
    let mut excl = LocalVec::<&[u8]>::new();
    let words = tokenizer.take_rest().split(|&c| isspace(i32::from(c)) != 0);
    for word in words.filter(|word| !word.is_empty()) {
        match word.strip_prefix(b"-") {
            Some(word) => excl.push(word), // Throws
            None => incl.push(word),       // Throws
        }
    }

    let mut includes = MaybeUninit::uninit();
    let mut excludes = MaybeUninit::uninit();
    // SAFETY: the sets stay in place, and are constructed. The words are parts of the text,
    // so they are readable, and there is a readable byte after each of them. The strings
    // stay in place too.
    unsafe {
        let includes = TreeGuard::new(includes.as_mut_ptr(), StdString::destroy);
        let excludes = TreeGuard::new(excludes.as_mut_ptr(), StdString::destroy);

        for word in incl.iter() {
            tokenizer.reset(word); // Throws
            tokenizer.next(); // Throws
            if word.ends_with(b"*") {
                let mut prefix = StdStringObj::new();
                prefix.construct(|s| StdString::construct_from(s.cast(), tokenizer.token())); // Throws
                string_push_back(prefix.ptr(), b'*'); // Throws
                StringSet::insert(includes.as_mut_ptr(), prefix.string().as_bytes()); // Throws
            } else {
                StringSet::emplace_string(includes.as_mut_ptr(), tokenizer.token()); // Throws
            }
            if tokenizer.next() {
                throw_invalid_argument(NON_ALNUM);
            }
        }
        for word in excl.iter() {
            tokenizer.reset(word); // Throws
            tokenizer.next(); // Throws
            let mut token = StdStringObj::new();
            token.construct(|s| StdString::construct_from(s.cast(), tokenizer.token())); // Throws
            let token = token.string().as_bytes();
            if includes.tree().contains(token) {
                throw_invalid_argument(b"You can't include and exclude the same token");
            }
            StringSet::emplace_string(excludes.as_mut_ptr(), token); // Throws
            if tokenizer.next() {
                throw_invalid_argument(NON_ALNUM);
            }
        }

        // `return {includes, excludes};` copies both sets into the result.
        let first = TreeGuard::new(&raw mut (*out).includes, StdString::destroy);
        StringSet::copy_strings(first.as_mut_ptr(), includes.tree()); // Throws
        let second = TreeGuard::new(&raw mut (*out).excludes, StdString::destroy);
        StringSet::copy_strings(second.as_mut_ptr(), excludes.tree()); // Throws
        second.release();
        first.release();
    }
    out
}

impl TokenEntry {
    /// The destructor of the pair: the ranges, the positions, then the string.
    ///
    /// # Safety
    /// `this` must be constructed, and is not used again.
    unsafe fn destroy(this: *mut Self) {
        // SAFETY: same contract.
        unsafe {
            (*this).info.ranges.free();
            (*this).info.positions.free();
            StdString::destroy(&raw mut (*this).token);
        }
    }
}

/// `TokenInfoMap Tokenizer::get_token_info()`: per token, its positions and
/// character ranges; a repeated token halves its frequency increment, and
/// the final weight scales the frequency by the token's share of the text.
///
/// # Safety
/// `out` must be writable, and `this` a tokenizer with a readable text.
#[export_name = "_ZN5realm9Tokenizer14get_token_infoB5cxx11Ev"]
pub unsafe extern "C-unwind" fn tokenizer_get_token_info(
    out: *mut TokenInfoMap,
    this: *mut Tokenizer,
) -> *mut TokenInfoMap {
    // SAFETY: same contract. The map is constructed, and stays in place, as the strings do.
    unsafe {
        let tokenizer = &mut *this;
        let info = TreeGuard::new(out, TokenEntry::destroy);
        let mut num_tokens: u32 = 0;
        while tokenizer.next() {
            // `info.find(std::string(get_token()))`
            let found = {
                let mut token = StdStringObj::new();
                token.construct(|s| StdString::construct_from(s.cast(), tokenizer.token())); // Throws
                let token = token.string().as_bytes();
                (*out).find_mut(|entry| entry.token.as_bytes().cmp(token))
            };
            let range = tokenizer.range;
            if let Some(TokenEntry { info, .. }) = found {
                info.positions.push(num_tokens); // Throws
                info.ranges.push(range); // Throws
                info.weight *= 2.0;
                info.frequency += 1.0 / info.weight;
            } else {
                // `info.emplace(std::string(get_token()), TokenInfo(num_tokens, get_range()))`:
                // the TokenInfo argument is built first, then the string.
                let mut positions = LocalVec::new();
                positions.push(num_tokens); // Throws
                let mut ranges = LocalVec::new();
                ranges.push(range); // Throws
                let mut token = StdStringObj::new();
                token.construct(|s| StdString::construct_from(s.cast(), tokenizer.token())); // Throws
                let token = token.ptr().cast::<StdString>();
                RbTree::emplace(
                    out,
                    |entry| entry.token.as_bytes().cmp((*token).as_bytes()),
                    |entry| {
                        StdString::move_construct(&raw mut (*entry).token, token);
                        (&raw mut (*entry).info).write(TokenInfo {
                            weight: 1.0,
                            frequency: 1.0,
                            positions: positions.into_inner(),
                            ranges: ranges.into_inner(),
                        });
                    },
                ); // Throws
            }
            num_tokens = num_tokens.wrapping_add(1);
        }
        for TokenEntry { info, .. } in (*out).iter_mut() {
            let coeff = (0.5 * info.positions.len() as f64) / f64::from(num_tokens) + 0.5;
            info.weight = info.frequency * coeff;
        }
        info.release();
    }
    out
}
