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

use crate::abi::layout as L;
use crate::cxx::{operator_new, PendingException};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

#[repr(transparent)]
pub struct Slot(*const u8);
unsafe impl Sync for Slot {}

extern "C" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    fn isspace(c: i32) -> i32;
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(left: bool, z: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_increment(n: *mut u8) -> *mut u8;
    #[link_name = "_ZSt18_Rb_tree_decrementPSt18_Rb_tree_node_base"]
    fn rb_decrement(n: *mut u8) -> *mut u8;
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

extern "C-unwind" {
    #[link_name = "_ZN5realm15InvalidArgumentC1ESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn invalid_argument_ctor(this: *mut u8, len: usize, data: *const u8);
}

const _: () = assert!(
    L::Tokenizer_SIZE == 128
        && L::StringView_len_then_ptr
        && L::StdVector_start == 0
        && L::StdVector_finish == 8
        && L::StdVector_end_of_storage == 16
        && L::RbNode_value == 32
        && L::RbNodeString_SIZE == L::RbNode_value + L::StdString_SIZE
        && L::RbNodeTokenInfo_SIZE == L::RbNode_value + L::PairStringTokenInfo_second + L::TokenInfo_SIZE
        && L::StdPairSets_second == L::StdSet_SIZE
        && L::StdSet_SIZE == L::StdMap_SIZE
        && L::RbNode_red == 0
);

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

const VT_RESET: usize = 2 * 8;
const VT_NEXT: usize = 3 * 8;

#[export_name = "_ZN5realm9TokenizerD2Ev"]
pub unsafe extern "C" fn tokenizer_d2(_this: *mut u8) {}

#[export_name = "_ZN5realm9TokenizerD1Ev"]
pub unsafe extern "C" fn tokenizer_d1(_this: *mut u8) {}

#[export_name = "_ZN5realm9TokenizerD0Ev"]
pub unsafe extern "C" fn tokenizer_d0(this: *mut u8) {
    operator_delete(this, L::Tokenizer_SIZE);
}

#[export_name = "_ZN5realm16DefaultTokenizerD2Ev"]
pub unsafe extern "C" fn default_tokenizer_d2(_this: *mut u8) {}

#[export_name = "_ZN5realm16DefaultTokenizerD1Ev"]
pub unsafe extern "C" fn default_tokenizer_d1(_this: *mut u8) {}

#[export_name = "_ZN5realm16DefaultTokenizerD0Ev"]
pub unsafe extern "C" fn default_tokenizer_d0(this: *mut u8) {
    operator_delete(this, L::Tokenizer_SIZE);
}

/// `std::unique_ptr<Tokenizer> Tokenizer::get_instance()`:
/// `make_unique<DefaultTokenizer>()` value-initialises, so the object is
/// zeroed before its vptr is set.
#[export_name = "_ZN5realm9Tokenizer12get_instanceEv"]
pub unsafe extern "C-unwind" fn tokenizer_get_instance(out: *mut *mut u8) -> *mut *mut u8 {
    let p = operator_new(L::Tokenizer_SIZE);
    core::ptr::write_bytes(p, 0, L::Tokenizer_SIZE);
    *(p as *mut *const u8) = (DEFAULT_TOKENIZER_VTABLE.as_ptr() as *const u8).wrapping_add(16);
    *out = p;
    out
}

// --- Tokenizer fields ---

#[inline(always)]
unsafe fn field<T>(t: *mut u8, off: usize) -> *mut T {
    t.add(off) as *mut T
}

/// `get_token()`: the buffer and `m_size`.
#[inline(always)]
unsafe fn token<'a>(t: *mut u8) -> &'a [u8] {
    core::slice::from_raw_parts(t.add(L::Tokenizer_m_buffer), *field::<usize>(t, L::Tokenizer_m_size))
}

#[inline(always)]
unsafe fn virt_reset(t: *mut u8, len: usize, data: *const u8) {
    let vt = *(t as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*mut u8, usize, *const u8) -> *mut u8 =
        core::mem::transmute(*(vt.add(VT_RESET) as *const *const u8));
    f(t, len, data);
}

#[inline(always)]
unsafe fn virt_next(t: *mut u8) -> bool {
    let vt = *(t as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*mut u8) -> bool =
        core::mem::transmute(*(vt.add(VT_NEXT) as *const *const u8));
    f(t)
}

/// `Tokenizer& Tokenizer::reset(std::string_view text)`.
#[export_name = "_ZN5realm9Tokenizer5resetESt17basic_string_viewIcSt11char_traitsIcEE"]
pub unsafe extern "C" fn tokenizer_reset(this: *mut u8, len: usize, data: *const u8) -> *mut u8 {
    *field::<usize>(this, L::Tokenizer_m_text) = len;
    *field::<*const u8>(this, L::Tokenizer_m_text + 8) = data;
    *field::<*const u8>(this, L::Tokenizer_m_start_pos) = data;
    *field::<*const u8>(this, L::Tokenizer_m_cur_pos) = data;
    *field::<*const u8>(this, L::Tokenizer_m_end_pos) = data.wrapping_add(len);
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

/// `bool DefaultTokenizer::next()`. The cursor is compared with `<` and can
/// step past the end on a truncated multi-byte sequence, exactly as in the
/// C++, which also reads the byte after a trailing 2-byte lead byte.
#[export_name = "_ZN5realm16DefaultTokenizer4nextEv"]
pub unsafe extern "C" fn default_tokenizer_next(this: *mut u8) -> bool {
    const SEARCHING: u8 = 0;
    const BUILDING: u8 = 1;
    const FINISHED: u8 = 2;
    let buf = this.add(L::Tokenizer_m_buffer);
    let size = L::Tokenizer_s_buffer_size;
    let mut b = 0usize;
    let mut state = SEARCHING;
    let start_pos = *field::<*const u8>(this, L::Tokenizer_m_start_pos) as usize;
    let end_pos = *field::<*const u8>(this, L::Tokenizer_m_end_pos) as usize;
    let mut cur = *field::<*const u8>(this, L::Tokenizer_m_cur_pos) as usize;
    while cur < end_pos && state != FINISHED {
        let c = *(cur as *const u8);
        let mut is_alnum = false;
        if c.is_ascii_digit() || c.is_ascii_lowercase() {
            is_alnum = true;
            if b < size {
                *buf.add(b) = c;
                b += 1;
            }
        } else if c.is_ascii_uppercase() {
            is_alnum = true;
            if b < size {
                *buf.add(b) = c + 0x20;
                b += 1;
            }
        } else if c > 0x7f {
            let i = c as u32;
            if (i & 0xE0) == 0xC0 {
                cur = cur.wrapping_add(1);
                let u = ((i << 6) + (*(cur as *const u8) as u32 & 0x3F)) & 0x7FF;
                if (0xC0..0xFF).contains(&u) {
                    is_alnum = true;
                    let o = UTF8_MAP[(u & 0x3F) as usize];
                    if o != 0 {
                        if o < 0x80 {
                            if b < size {
                                *buf.add(b) = o;
                                b += 1;
                            }
                        } else if b < size - 1 {
                            *buf.add(b) = (o >> 6) | 0xC0;
                            *buf.add(b + 1) = (o & 0x3F) | 0x80;
                            b += 2;
                        }
                    }
                }
            } else if (i & 0xF0) == 0xE0 {
                cur = cur.wrapping_add(2);
            } else if (i & 0xF8) == 0xF0 {
                cur = cur.wrapping_add(3);
            }
        }
        if is_alnum {
            if state == SEARCHING {
                *field::<u32>(this, L::Tokenizer_m_start) = cur.wrapping_sub(start_pos) as u32;
            }
            state = BUILDING;
        } else if state == BUILDING {
            *field::<u32>(this, L::Tokenizer_m_end) = cur.wrapping_sub(start_pos) as u32;
            state = FINISHED;
        }
        cur = cur.wrapping_add(1);
    }
    *field::<usize>(this, L::Tokenizer_m_cur_pos) = cur;
    *field::<usize>(this, L::Tokenizer_m_size) = b;
    state != SEARCHING
}

// --- std::string / std::vector helpers (libstdc++ representation) ---

#[inline(always)]
unsafe fn str_bytes<'a>(s: *const u8) -> &'a [u8] {
    core::slice::from_raw_parts(*(s.add(L::StdString_ptr) as *const *const u8), *(s.add(L::StdString_len) as *const usize))
}

/// `std::string(std::string&& src)` into the uninitialized 32 bytes at `dst`.
unsafe fn std_string_move(dst: *mut u8, src: *mut u8) {
    let sp = *(src.add(L::StdString_ptr) as *const *mut u8);
    let len = *(src.add(L::StdString_len) as *const usize);
    let src_local = src.add(L::StdString_local_buf);
    if sp == src_local {
        let dl = dst.add(L::StdString_local_buf);
        core::ptr::copy_nonoverlapping(src_local, dl, len + 1);
        *(dst.add(L::StdString_ptr) as *mut *mut u8) = dl;
    } else {
        *(dst.add(L::StdString_ptr) as *mut *mut u8) = sp;
        *(dst.add(L::StdString_heap_capacity) as *mut usize) = *(src.add(L::StdString_heap_capacity) as *const usize);
    }
    *(dst.add(L::StdString_len) as *mut usize) = len;
    *(src.add(L::StdString_ptr) as *mut *mut u8) = src_local;
    *(src.add(L::StdString_len) as *mut usize) = 0;
    *src_local = 0;
}

/// A `std::string` local of the C++ function (or a temporary), destroyed at
/// scope end or while an exception unwinds. Never moved once initialised.
struct LocalString {
    buf: [u64; 4],
    live: bool,
}

impl LocalString {
    fn new() -> Self {
        LocalString { buf: [0; 4], live: false }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    unsafe fn init_from(&mut self, bytes: &[u8]) {
        std_string_from_bytes(self.ptr(), bytes);
        self.live = true;
    }
    unsafe fn bytes<'a>(&mut self) -> &'a [u8] {
        str_bytes(self.ptr())
    }
    fn destroy(&mut self) {
        if core::mem::replace(&mut self.live, false) {
            unsafe { std_string_dispose(self.ptr()) }
        }
    }
}

impl Drop for LocalString {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// `std::vector<T>::emplace_back(v)` for a trivially copyable `T`
/// (`_M_realloc_insert` when full: capacity `size + max(size, 1)`, new
/// buffer first, then the element, the old elements, the old buffer freed).
unsafe fn vec_push<T: Copy>(v: *mut u8, val: T) {
    let es = core::mem::size_of::<T>();
    let start = *(v as *const *mut u8);
    let finish = *(v.add(8) as *const *mut u8);
    let eos = *(v.add(16) as *const *mut u8);
    if finish != eos {
        (finish as *mut T).write_unaligned(val);
        *(v.add(8) as *mut *mut u8) = finish.add(es);
        return;
    }
    let max = isize::MAX as usize / es;
    let n = (finish as usize - start as usize) / es;
    if max - n < 1 {
        length_error();
    }
    let mut len = n + core::cmp::max(n, 1);
    if len < n || len > max {
        len = max;
    }
    let nb = operator_new(len * es);
    (nb.add(n * es) as *mut T).write_unaligned(val);
    if n > 0 {
        core::ptr::copy(start, nb, n * es);
    }
    if !start.is_null() {
        operator_delete(start, eos as usize - start as usize);
    }
    *(v as *mut *mut u8) = nb;
    *(v.add(8) as *mut *mut u8) = nb.add((n + 1) * es);
    *(v.add(16) as *mut *mut u8) = nb.add(len * es);
}

#[cold]
unsafe fn length_error() -> ! {
    extern "C-unwind" {
        #[link_name = "_ZSt20__throw_length_errorPKc"]
        fn throw_length_error(what: *const u8) -> !;
    }
    throw_length_error(b"vector::_M_realloc_insert\0".as_ptr())
}

/// `std::vector<T>::~vector()` for a trivially destructible `T`.
unsafe fn vec_free(v: *mut u8) {
    let start = *(v as *const *mut u8);
    if !start.is_null() {
        operator_delete(start, *(v.add(16) as *const usize) - start as usize);
    }
}

/// A local `std::vector` of trivially copyable elements.
struct LocalVec {
    buf: [u64; 3],
}

impl LocalVec {
    fn new() -> Self {
        LocalVec { buf: [0; 3] }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
    fn len_of<T>(&self) -> usize {
        (self.buf[1] as usize - self.buf[0] as usize) / core::mem::size_of::<T>()
    }
}

impl Drop for LocalVec {
    fn drop(&mut self) {
        unsafe { vec_free(self.ptr()) }
    }
}

// --- _Rb_tree (GCC 13 stl_tree.h) ---

#[inline(always)]
unsafe fn link(n: *mut u8, off: usize) -> *mut *mut u8 {
    n.add(off) as *mut *mut u8
}
#[inline(always)]
unsafe fn left(n: *mut u8) -> *mut u8 {
    *link(n, L::RbNode_left)
}
#[inline(always)]
unsafe fn right(n: *mut u8) -> *mut u8 {
    *link(n, L::RbNode_right)
}
#[inline(always)]
unsafe fn header(t: *mut u8) -> *mut u8 {
    t.add(L::RbTree_header)
}
#[inline(always)]
unsafe fn root(t: *mut u8) -> *mut u8 {
    *link(header(t), L::RbNode_parent)
}
#[inline(always)]
unsafe fn count(t: *mut u8) -> *mut usize {
    t.add(L::RbTree_node_count) as *mut usize
}
/// The key of a node: the set's `std::string`, or the map pair's `first`.
#[inline(always)]
unsafe fn key<'a>(n: *mut u8) -> &'a [u8] {
    str_bytes(n.add(L::RbNode_value))
}

/// `_Rb_tree_header::_M_reset()` / the default constructor.
unsafe fn tree_init(t: *mut u8) {
    let h = header(t);
    *(h.add(L::RbNode_color) as *mut i32) = L::RbNode_red;
    *link(h, L::RbNode_parent) = core::ptr::null_mut();
    *link(h, L::RbNode_left) = h;
    *link(h, L::RbNode_right) = h;
    *count(t) = 0;
}

/// `_M_get_insert_unique_pos(k)`: `(x, y)`; `y` null means `x` holds `k`.
unsafe fn get_insert_unique_pos(t: *mut u8, k: &[u8]) -> (*mut u8, *mut u8) {
    let mut x = root(t);
    let mut y = header(t);
    let mut comp = true;
    while !x.is_null() {
        y = x;
        comp = k < key(x);
        x = if comp { left(x) } else { right(x) };
    }
    let mut j = y;
    if comp {
        if j == *link(header(t), L::RbNode_left) {
            return (x, y);
        }
        j = rb_decrement(j);
    }
    if key(j) < k {
        return (x, y);
    }
    (j, core::ptr::null_mut())
}

/// `_M_get_insert_hint_unique_pos(pos, k)`.
unsafe fn get_insert_hint_unique_pos(t: *mut u8, pos: *mut u8, k: &[u8]) -> (*mut u8, *mut u8) {
    let h = header(t);
    let leftmost = *link(h, L::RbNode_left);
    let rightmost = *link(h, L::RbNode_right);
    if pos == h {
        if *count(t) > 0 && key(rightmost) < k {
            return (core::ptr::null_mut(), rightmost);
        }
        return get_insert_unique_pos(t, k);
    }
    if k < key(pos) {
        if pos == leftmost {
            return (leftmost, leftmost);
        }
        let before = rb_decrement(pos);
        if key(before) < k {
            if right(before).is_null() {
                return (core::ptr::null_mut(), before);
            }
            return (pos, pos);
        }
        return get_insert_unique_pos(t, k);
    }
    if key(pos) < k {
        if pos == rightmost {
            return (core::ptr::null_mut(), rightmost);
        }
        let after = rb_increment(pos);
        if k < key(after) {
            if right(pos).is_null() {
                return (core::ptr::null_mut(), pos);
            }
            return (after, after);
        }
        return get_insert_unique_pos(t, k);
    }
    (pos, core::ptr::null_mut())
}

/// `_M_insert_node(x, p, z)`.
unsafe fn insert_node(t: *mut u8, x: *mut u8, p: *mut u8, z: *mut u8) {
    let insert_left = !x.is_null() || p == header(t) || key(z) < key(p);
    rb_insert_and_rebalance(insert_left, z, p, header(t));
    *count(t) += 1;
}

/// `_M_lower_bound(_M_begin(), _M_end(), k)`.
unsafe fn lower_bound(t: *mut u8, k: &[u8]) -> *mut u8 {
    let mut x = root(t);
    let mut y = header(t);
    while !x.is_null() {
        if key(x) >= k {
            y = x;
            x = left(x);
        } else {
            x = right(x);
        }
    }
    y
}

/// `find(k) != end()`.
unsafe fn contains(t: *mut u8, k: &[u8]) -> bool {
    let j = lower_bound(t, k);
    !(j == header(t) || k < key(j))
}

/// Frees a set node whose string is not constructed (the `_M_create_node`
/// catch path) when the string constructor throws.
struct NodeAlloc {
    node: *mut u8,
    size: usize,
}

impl Drop for NodeAlloc {
    fn drop(&mut self) {
        if !self.node.is_null() {
            unsafe { operator_delete(self.node, self.size) }
        }
    }
}

/// `_M_create_node(bytes)` for `set<string>`: node, then the string in it.
unsafe fn set_create_node(bytes: &[u8]) -> *mut u8 {
    let mut g = NodeAlloc { node: operator_new(L::RbNodeString_SIZE), size: L::RbNodeString_SIZE };
    std_string_from_bytes(g.node.add(L::RbNode_value), bytes);
    core::mem::replace(&mut g.node, core::ptr::null_mut())
}

/// `_M_drop_node` for `set<string>`.
unsafe fn set_drop_node(n: *mut u8) {
    std_string_dispose(n.add(L::RbNode_value));
    operator_delete(n, L::RbNodeString_SIZE);
}

/// `_M_emplace_unique(args)` for `set<string>` built from `bytes`
/// (`emplace(string_view)` and `emplace(string&)`): the node is built first
/// and dropped again if the key is already present.
unsafe fn set_emplace(t: *mut u8, bytes: &[u8]) {
    let z = set_create_node(bytes);
    // `_Auto_node`: drops the node if finding its position throws (it cannot).
    let (x, y) = get_insert_unique_pos(t, key(z));
    if !y.is_null() {
        insert_node(t, x, y, z);
    } else {
        set_drop_node(z);
    }
}

/// `_M_insert_unique(const string&)`: the position first, then a node only
/// when the key is new (`_M_insert_`, which decides the side before
/// allocating).
unsafe fn set_insert_copy(t: *mut u8, bytes: &[u8]) {
    let (x, p) = get_insert_unique_pos(t, bytes);
    if p.is_null() {
        return;
    }
    let insert_left = !x.is_null() || p == header(t) || bytes < key(p);
    let z = set_create_node(bytes);
    rb_insert_and_rebalance(insert_left, z, p, header(t));
    *count(t) += 1;
}

/// `_M_erase(x)` for `set<string>`: right subtree, node, then left.
unsafe fn set_erase(mut x: *mut u8) {
    while !x.is_null() {
        set_erase(right(x));
        let y = left(x);
        set_drop_node(x);
        x = y;
    }
}

/// `_M_clone_node`: a copy of `x`'s value and colour, no children.
unsafe fn set_clone_node(x: *mut u8) -> *mut u8 {
    let z = set_create_node(key(x));
    *(z.add(L::RbNode_color) as *mut i32) = *(x.add(L::RbNode_color) as *const i32);
    *link(z, L::RbNode_left) = core::ptr::null_mut();
    *link(z, L::RbNode_right) = core::ptr::null_mut();
    z
}

/// Erases a partly copied subtree if the copy throws (`_M_copy`'s catch).
struct SubtreeGuard(*mut u8);

impl Drop for SubtreeGuard {
    fn drop(&mut self) {
        unsafe { set_erase(self.0) }
    }
}

/// `_M_copy<false>(x, p)`: structural copy, recursing right, iterating left.
unsafe fn set_copy_subtree(mut x: *mut u8, mut p: *mut u8) -> *mut u8 {
    let top = set_clone_node(x);
    *link(top, L::RbNode_parent) = p;
    let guard = SubtreeGuard(top);
    if !right(x).is_null() {
        *link(top, L::RbNode_right) = set_copy_subtree(right(x), top);
    }
    p = top;
    x = left(x);
    while !x.is_null() {
        let y = set_clone_node(x);
        *link(p, L::RbNode_left) = y;
        *link(y, L::RbNode_parent) = p;
        if !right(x).is_null() {
            *link(y, L::RbNode_right) = set_copy_subtree(right(x), y);
        }
        p = y;
        x = left(x);
    }
    core::mem::forget(guard);
    top
}

/// `set<string>(const set<string>&)` into the uninitialized 48 bytes at `dst`.
unsafe fn set_copy_construct(dst: *mut u8, src: *mut u8) {
    tree_init(dst);
    let r = root(src);
    if r.is_null() {
        return;
    }
    let nr = set_copy_subtree(r, header(dst));
    *link(header(dst), L::RbNode_parent) = nr;
    let mut m = nr;
    while !left(m).is_null() {
        m = left(m);
    }
    *link(header(dst), L::RbNode_left) = m;
    let mut m = nr;
    while !right(m).is_null() {
        m = right(m);
    }
    *link(header(dst), L::RbNode_right) = m;
    *count(dst) = *count(src);
}

/// A `std::set<std::string>`: a local of the C++ function, or the caller's
/// result object while it is being built (`release` once it is returned).
/// Self-referencing: never moved after `init`.
struct SetGuard {
    t: *mut u8,
}

impl SetGuard {
    unsafe fn init(t: *mut u8) -> Self {
        tree_init(t);
        SetGuard { t }
    }
    fn release(self) {
        core::mem::forget(self);
    }
}

impl Drop for SetGuard {
    fn drop(&mut self) {
        unsafe { set_erase(root(self.t)) }
    }
}

/// `std::set<std::string> Tokenizer::get_all_tokens()`.
#[export_name = "_ZN5realm9Tokenizer14get_all_tokensB5cxx11Ev"]
pub unsafe extern "C-unwind" fn tokenizer_get_all_tokens(out: *mut u8, this: *mut u8) -> *mut u8 {
    let tokens = SetGuard::init(out);
    while virt_next(this) {
        set_emplace(out, token(this));
    }
    tokens.release();
    out
}

#[cold]
/// `throw InvalidArgument(msg)` with the message built after the exception
/// object is allocated (`build` writes a `std::string` into its argument).
pub(crate) unsafe fn throw_invalid_argument_built(build: impl FnOnce(*mut u8)) -> ! {
    let pe = PendingException::new(L::InvalidArgument_SIZE);
    let mut msg = [0u64; 4];
    let m = msg.as_mut_ptr().cast::<u8>();
    build(m);
    let g = crate::query_engine::StringGuard(m);
    invalid_argument_ctor(pe.ptr(), crate::serializer::s_len(m), crate::serializer::s_ptr(m));
    drop(g);
    pe.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
}

#[cold]
pub(crate) unsafe fn throw_invalid_argument(msg: &[u8]) -> ! {
    let pe = PendingException::new(L::InvalidArgument_SIZE);
    invalid_argument_ctor(pe.ptr(), msg.len(), msg.as_ptr());
    pe.throw(&raw const TYPEINFO_INVALID_ARGUMENT, invalid_argument_dtor)
}

const NON_ALNUM: &[u8] = b"Non alphanumeric characters not allowed inside search word";

/// `std::pair<std::set<std::string>, std::set<std::string>>
/// Tokenizer::get_search_tokens()`: splits the text at white space; a word
/// starting with `-` is an exclusion. Each word must be a single token; a
/// trailing `*` on an inclusion is kept.
#[export_name = "_ZN5realm9Tokenizer17get_search_tokensB5cxx11Ev"]
pub unsafe extern "C-unwind" fn tokenizer_get_search_tokens(out: *mut u8, this: *mut u8) -> *mut u8 {
    // string_view elements: (len, ptr).
    let mut incl = LocalVec::new();
    let mut excl = LocalVec::new();

    let mut begin: *const u8 = core::ptr::null();
    let mut end: *const u8 = core::ptr::null();
    let mut add_token = |begin: &mut *const u8, end: *const u8| {
        if !begin.is_null() {
            if **begin == b'-' {
                *begin = begin.add(1);
                vec_push(excl.ptr(), [end as usize - *begin as usize, *begin as usize]);
            } else {
                vec_push(incl.ptr(), [end as usize - *begin as usize, *begin as usize]);
            }
            *begin = core::ptr::null();
        }
    };
    let end_pos = *field::<*const u8>(this, L::Tokenizer_m_end_pos);
    loop {
        let cur = *field::<*const u8>(this, L::Tokenizer_m_cur_pos);
        if cur == end_pos {
            break;
        }
        if isspace(*cur as i32) != 0 {
            add_token(&mut begin, end);
        } else if !begin.is_null() {
            end = end.add(1);
        } else {
            begin = cur;
            end = cur.add(1);
        }
        *field::<*const u8>(this, L::Tokenizer_m_cur_pos) = cur.add(1);
    }
    add_token(&mut begin, end);
    drop(add_token);

    let mut includes_buf = [0u64; L::StdSet_SIZE / 8];
    let includes = SetGuard::init(includes_buf.as_mut_ptr().cast());
    let mut excludes_buf = [0u64; L::StdSet_SIZE / 8];
    let excludes = SetGuard::init(excludes_buf.as_mut_ptr().cast());

    let incl_start = incl.buf[0] as *const [usize; 2];
    for i in 0..incl.len_of::<[usize; 2]>() {
        let [len, ptr] = *incl_start.add(i);
        virt_reset(this, len, ptr as *const u8);
        virt_next(this);
        if *((ptr + len - 1) as *const u8) == b'*' {
            let mut s = LocalString::new();
            s.init_from(token(this));
            crate::serializer::string_push_back(s.ptr(), b'*');
            set_insert_copy(includes.t, s.bytes());
            s.destroy();
        } else {
            set_emplace(includes.t, token(this));
        }
        if virt_next(this) {
            throw_invalid_argument(NON_ALNUM);
        }
    }
    let excl_start = excl.buf[0] as *const [usize; 2];
    for i in 0..excl.len_of::<[usize; 2]>() {
        let [len, ptr] = *excl_start.add(i);
        virt_reset(this, len, ptr as *const u8);
        virt_next(this);
        let mut t = LocalString::new();
        t.init_from(token(this));
        if contains(includes.t, t.bytes()) {
            throw_invalid_argument(b"You can't include and exclude the same token");
        }
        set_emplace(excludes.t, t.bytes());
        if virt_next(this) {
            throw_invalid_argument(NON_ALNUM);
        }
        t.destroy();
    }

    // `return {includes, excludes};` copies both sets into the result.
    set_copy_construct(out, includes.t);
    let first = SetGuard { t: out };
    set_copy_construct(out.add(L::StdPairSets_second), excludes.t);
    first.release();
    drop(excludes);
    drop(includes);
    drop(excl);
    drop(incl);
    out
}

// --- std::map<std::string, TokenInfo> ---

const TI: usize = L::RbNode_value + L::PairStringTokenInfo_second;

/// `_M_drop_node` for the map: `~TokenInfo` (ranges, positions), `~string`.
unsafe fn map_drop_node(n: *mut u8) {
    vec_free(n.add(TI + L::TokenInfo_ranges));
    vec_free(n.add(TI + L::TokenInfo_positions));
    std_string_dispose(n.add(L::RbNode_value));
    operator_delete(n, L::RbNodeTokenInfo_SIZE);
}

unsafe fn map_erase(mut x: *mut u8) {
    while !x.is_null() {
        map_erase(right(x));
        let y = left(x);
        map_drop_node(x);
        x = y;
    }
}

/// The result map while it is built: erased if an exception escapes.
struct MapGuard(*mut u8);

impl Drop for MapGuard {
    fn drop(&mut self) {
        unsafe { map_erase(root(self.0)) }
    }
}

/// A `TokenInfo` temporary: two vectors, destroyed ranges first.
struct LocalTokenInfo {
    weight: f64,
    frequency: f64,
    positions: LocalVec,
    ranges: LocalVec,
}

impl Drop for LocalTokenInfo {
    fn drop(&mut self) {
        // Fields drop in declaration order; ~TokenInfo destroys `ranges`
        // before `positions`.
        unsafe { vec_free(self.ranges.ptr()) };
        self.ranges.buf = [0; 3];
    }
}

/// `TokenInfoMap Tokenizer::get_token_info()`: per token, its positions and
/// character ranges; a repeated token halves its frequency increment, and
/// the final weight scales the frequency by the token's share of the text.
#[export_name = "_ZN5realm9Tokenizer14get_token_infoB5cxx11Ev"]
pub unsafe extern "C-unwind" fn tokenizer_get_token_info(out: *mut u8, this: *mut u8) -> *mut u8 {
    tree_init(out);
    let info = MapGuard(out);
    let mut num_tokens: u32 = 0;
    while virt_next(this) {
        // `info.find(std::string(get_token()))`
        let it = {
            let mut tmp = LocalString::new();
            tmp.init_from(token(this));
            let k = tmp.bytes();
            let j = lower_bound(out, k);
            let it = if j == header(out) || k < key(j) { header(out) } else { j };
            tmp.destroy();
            it
        };
        let range: [u32; 2] = *field::<[u32; 2]>(this, L::Tokenizer_m_start);
        if it == header(out) {
            // `info.emplace(std::string(get_token()), TokenInfo(num_tokens, get_range()))`:
            // the TokenInfo argument is built first, then the string.
            let mut ti =
                LocalTokenInfo { weight: 1.0, frequency: 1.0, positions: LocalVec::new(), ranges: LocalVec::new() };
            vec_push(ti.positions.ptr(), num_tokens);
            vec_push(ti.ranges.ptr(), range);
            let mut k = LocalString::new();
            k.init_from(token(this));
            let kb = k.bytes();
            let i = lower_bound(out, kb);
            if i == header(out) || kb < key(i) {
                // `emplace_hint(i, ...)`: the node is built by moving both
                // arguments in, then positioned with the hint.
                let mut g = NodeAlloc { node: operator_new(L::RbNodeTokenInfo_SIZE), size: L::RbNodeTokenInfo_SIZE };
                let z = g.node;
                std_string_move(z.add(L::RbNode_value), k.ptr());
                let zt = z.add(TI);
                *(zt.add(L::TokenInfo_weight) as *mut f64) = ti.weight;
                *(zt.add(L::TokenInfo_frequency) as *mut f64) = ti.frequency;
                core::ptr::copy_nonoverlapping(ti.positions.buf.as_ptr(), zt.add(L::TokenInfo_positions) as *mut u64, 3);
                core::ptr::copy_nonoverlapping(ti.ranges.buf.as_ptr(), zt.add(L::TokenInfo_ranges) as *mut u64, 3);
                ti.positions.buf = [0; 3];
                ti.ranges.buf = [0; 3];
                g.node = core::ptr::null_mut();
                let (x, y) = get_insert_hint_unique_pos(out, i, key(z));
                if !y.is_null() {
                    insert_node(out, x, y, z);
                } else {
                    map_drop_node(z);
                }
            }
            k.destroy();
            drop(ti);
        } else {
            let n = it.add(TI);
            vec_push(n.add(L::TokenInfo_positions), num_tokens);
            vec_push(n.add(L::TokenInfo_ranges), range);
            let w = n.add(L::TokenInfo_weight) as *mut f64;
            let f = n.add(L::TokenInfo_frequency) as *mut f64;
            *w *= 2.0;
            *f += 1.0 / *w;
        }
        num_tokens = num_tokens.wrapping_add(1);
    }
    let mut it = *link(header(out), L::RbNode_left);
    while it != header(out) {
        let n = it.add(TI);
        let pv = n.add(L::TokenInfo_positions);
        let npos = (*(pv.add(8) as *const usize) - *(pv as *const usize)) / 4;
        let coeff = (0.5 * npos as f64) / num_tokens as f64 + 0.5;
        let f = *(n.add(L::TokenInfo_frequency) as *const f64);
        *(n.add(L::TokenInfo_weight) as *mut f64) = f * coeff;
        it = rb_increment(it);
    }
    core::mem::forget(info);
    out
}

/// `std::set<std::string>` access for other ported units (index_string).
pub(crate) mod string_set {
    use super::*;

    /// `std::set<std::string>()` at `t` (48 bytes).
    pub(crate) unsafe fn init(t: *mut u8) {
        tree_init(t)
    }
    /// `~set()`
    pub(crate) unsafe fn destroy(t: *mut u8) {
        set_erase(root(t))
    }
    pub(crate) unsafe fn is_empty(t: *mut u8) -> bool {
        *count(t) == 0
    }
    /// `begin()` / `end()` / `++it` / `*it` for hand-written merges.
    pub(crate) unsafe fn begin(t: *mut u8) -> *mut u8 {
        left(header(t))
    }
    pub(crate) unsafe fn end(t: *mut u8) -> *mut u8 {
        header(t)
    }
    pub(crate) unsafe fn next(n: *mut u8) -> *mut u8 {
        rb_increment(n)
    }
    pub(crate) unsafe fn value<'a>(n: *mut u8) -> &'a [u8] {
        key(n)
    }
}
