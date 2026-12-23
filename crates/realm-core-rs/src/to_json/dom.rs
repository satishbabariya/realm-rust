//! The nlohmann::json 3.11.2 DOM that `Obj::set_json` parses into
//! (`basic_json<std::map, std::vector, std::string, bool, int64_t, uint64_t,
//! double>`), in its C++ layout and with libstdc++'s allocation behaviour.
//!
//! Nothing outside this file reads the DOM, so the layout only matters for
//! the heap: every container is a separate `operator new` block of the C++
//! size (string 32, vector 24, map 48, map node 80, value 16), grown the way
//! libstdc++ grows it, and freed in the order `json_value::destroy` frees it
//! (the flattening loop, then `std::map`'s `_M_erase` walk, whose order
//! depends on the red-black tree's shape - which is why the tree is
//! libstdc++'s own `_Rb_tree_insert_and_rebalance`).

use crate::cxx::{operator_delete, operator_new};
use crate::serializer::s_bytes;
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::null_mut;

// `nlohmann::detail::value_t`
pub(super) const T_NULL: u8 = 0;
pub(super) const T_OBJECT: u8 = 1;
pub(super) const T_ARRAY: u8 = 2;
pub(super) const T_STRING: u8 = 3;
pub(super) const T_BOOLEAN: u8 = 4;
pub(super) const T_INTEGER: u8 = 5;
pub(super) const T_UNSIGNED: u8 = 6;
pub(super) const T_FLOAT: u8 = 7;
pub(super) const T_DISCARDED: u8 = 9;

/// `basic_json`: `value_t m_type` then the 8-byte `json_value` union.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct J {
    pub t: u8,
    pub v: u64,
}
const _: () = assert!(core::mem::size_of::<J>() == 16);

impl J {
    pub const NULL: J = J { t: T_NULL, v: 0 };

    pub fn boolean(b: bool) -> J {
        J { t: T_BOOLEAN, v: b as u64 }
    }
    pub fn integer(i: i64) -> J {
        J { t: T_INTEGER, v: i as u64 }
    }
    pub fn unsigned(u: u64) -> J {
        J { t: T_UNSIGNED, v: u }
    }
    pub fn float(d: f64) -> J {
        J { t: T_FLOAT, v: d.to_bits() }
    }

    /// `basic_json(const string_t&)`: `create<string_t>(s)` - the 32-byte
    /// string object, then its copy-constructed buffer.
    pub unsafe fn string(bytes: &[u8]) -> J {
        let s = operator_new(STRING_SIZE);
        let guard = Block(s, STRING_SIZE);
        std_string_from_bytes(s, bytes);
        core::mem::forget(guard);
        J { t: T_STRING, v: s as u64 }
    }

    /// `basic_json(value_t::object)`: an empty `std::map`.
    pub unsafe fn object() -> J {
        let m = operator_new(MAP_SIZE);
        map_init(m);
        J { t: T_OBJECT, v: m as u64 }
    }

    /// `basic_json(value_t::array)`: an empty `std::vector`.
    pub unsafe fn array() -> J {
        let a = operator_new(VEC_SIZE).cast::<VecJ>();
        a.write(VecJ::EMPTY);
        J { t: T_ARRAY, v: a as u64 }
    }

    pub fn str_ptr(&self) -> *mut u8 {
        self.v as *mut u8
    }
    pub fn arr(&self) -> *mut VecJ {
        self.v as *mut VecJ
    }
    pub fn map(&self) -> *mut u8 {
        self.v as *mut u8
    }
    pub unsafe fn str_bytes<'a>(&self) -> &'a [u8] {
        s_bytes(self.str_ptr())
    }
}

/// An `operator new` block not yet owned by the DOM: freed if its
/// construction unwinds (as `create<T>`'s unique_ptr and `_M_realloc_insert`
/// do), disarmed with `mem::forget` once ownership passes on.
struct Block(*mut u8, usize);

impl Drop for Block {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, self.1) }
    }
}

/// The move constructor: the source is left null.
unsafe fn take(src: *mut J) -> J {
    let v = *src;
    *src = J::NULL;
    v
}

/// `basic_json::operator=(basic_json other)`: swap, then the parameter (now
/// holding the old value) is destroyed.
pub(super) unsafe fn assign(dst: *mut J, value: J) {
    let old = *dst;
    *dst = value;
    destroy(old);
}

// ---------------------------------------------------------------------------
// std::vector<basic_json> and std::vector<basic_json*>
// ---------------------------------------------------------------------------

const STRING_SIZE: usize = 32;
const VEC_SIZE: usize = 24;
const MAP_SIZE: usize = 48;
const NODE_SIZE: usize = 80;

/// `std::vector<T>`: begin, end, end of storage.
#[repr(C)]
pub(super) struct Vector<T> {
    pub b: *mut T,
    pub e: *mut T,
    pub c: *mut T,
}
pub(super) type VecJ = Vector<J>;
const _: () = assert!(core::mem::size_of::<VecJ>() == VEC_SIZE);

impl<T: Copy> Vector<T> {
    pub const EMPTY: Self = Vector { b: null_mut(), e: null_mut(), c: null_mut() };

    pub unsafe fn len(&self) -> usize {
        self.e.offset_from(self.b) as usize
    }
    unsafe fn cap(&self) -> usize {
        self.c.offset_from(self.b) as usize
    }

    /// Move the elements to a new buffer of `n` and free the old one
    /// (`_M_deallocate(p, cap)`, sized).
    unsafe fn relocate(&mut self, p: *mut T, n: usize) {
        let len = self.len();
        if len != 0 {
            core::ptr::copy_nonoverlapping(self.b, p, len);
        }
        self.free();
        self.b = p;
        self.e = p.add(len);
        self.c = p.add(n);
    }

    /// `emplace_back` / `push_back`: when full, `_M_realloc_insert` allocates
    /// `size + max(size, 1)` elements, constructs the new one (`make`, which
    /// may allocate), relocates the old ones and frees the old buffer.
    pub unsafe fn emplace_back(&mut self, make: impl FnOnce() -> T) -> *mut T {
        if self.e != self.c {
            let slot = self.e;
            slot.write(make());
            self.e = slot.add(1);
            return slot;
        }
        let len = self.len();
        let n = len + len.max(1);
        let p = operator_new(n * core::mem::size_of::<T>()).cast::<T>();
        let guard = Block(p.cast(), n * core::mem::size_of::<T>());
        p.add(len).write(make());
        core::mem::forget(guard);
        self.relocate(p, n);
        self.e = p.add(len + 1);
        p.add(len)
    }

    /// `reserve(n)`
    pub unsafe fn reserve(&mut self, n: usize) {
        if n > self.cap() {
            let p = operator_new(n * core::mem::size_of::<T>()).cast::<T>();
            self.relocate(p, n);
        }
    }

    /// The buffer free of the destructor (the elements are already gone).
    pub unsafe fn free(&mut self) {
        if !self.b.is_null() {
            operator_delete(self.b.cast(), self.cap() * core::mem::size_of::<T>());
        }
    }

    pub unsafe fn back(&self) -> T {
        *self.e.sub(1)
    }
    pub unsafe fn pop_back(&mut self) {
        self.e = self.e.sub(1);
    }
}

/// `std::vector<char>`, as the lexer's `token_string`.
pub(super) type VecChar = Vector<u8>;

/// `std::vector<bool>`, as the parser's `states`: 64-bit words, grown by
/// `_M_insert_aux` to `size + max(size, 1)` bits (rounded up to words).
pub(super) struct VecBool {
    words: *mut u64,
    nwords: usize,
    size: usize,
}

impl VecBool {
    pub const EMPTY: VecBool = VecBool { words: null_mut(), nwords: 0, size: 0 };

    pub unsafe fn push(&mut self, bit: bool) {
        if self.size == self.nwords * 64 {
            let len = self.size + self.size.max(1);
            let n = len.div_ceil(64);
            let p = operator_new(n * 8).cast::<u64>();
            // libstdc++ leaves the words uninitialized; only bits below
            // `size` are ever read, but Rust must not read uninit memory.
            core::ptr::write_bytes(p, 0, n);
            if self.nwords != 0 {
                core::ptr::copy_nonoverlapping(self.words, p, self.nwords);
            }
            self.free();
            self.words = p;
            self.nwords = n;
        }
        let w = self.words.add(self.size / 64);
        let m = 1u64 << (self.size % 64);
        if bit {
            *w |= m;
        } else {
            *w &= !m;
        }
        self.size += 1;
    }
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }
    pub unsafe fn back(&self) -> bool {
        let i = self.size - 1;
        *self.words.add(i / 64) & (1u64 << (i % 64)) != 0
    }
    pub fn pop(&mut self) {
        self.size -= 1;
    }
    unsafe fn free(&mut self) {
        if !self.words.is_null() {
            operator_delete(self.words.cast(), self.nwords * 8);
        }
    }
}

impl Drop for VecBool {
    fn drop(&mut self) {
        unsafe { self.free() }
    }
}

// ---------------------------------------------------------------------------
// std::map<std::string, basic_json, std::less<>>
// ---------------------------------------------------------------------------
//
// The map is 48 bytes: the (empty) comparator, the 32-byte header node
// (color, root, leftmost, rightmost) and the node count. A node is the
// 32-byte `_Rb_tree_node_base`, the key string and the value.

const M_HEADER: usize = 8;
const M_COUNT: usize = 40;
const N_PARENT: usize = 8;
const N_LEFT: usize = 16;
const N_RIGHT: usize = 24;
const N_KEY: usize = 32;
const N_VALUE: usize = 64;

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZSt29_Rb_tree_insert_and_rebalancebPSt18_Rb_tree_node_baseS0_RS_"]
    fn rb_insert_and_rebalance(insert_left: bool, x: *mut u8, p: *mut u8, header: *mut u8);
    #[link_name = "_ZSt18_Rb_tree_incrementPSt18_Rb_tree_node_base"]
    fn rb_increment(x: *mut u8) -> *mut u8;
}

#[inline]
unsafe fn link(n: *mut u8, off: usize) -> *mut *mut u8 {
    n.add(off).cast()
}

unsafe fn key<'a>(n: *mut u8) -> &'a [u8] {
    s_bytes(n.add(N_KEY))
}

unsafe fn map_init(m: *mut u8) {
    let h = m.add(M_HEADER);
    *h.cast::<u32>() = 0; // _S_red
    *link(h, N_PARENT) = null_mut();
    *link(h, N_LEFT) = h;
    *link(h, N_RIGHT) = h;
    *m.add(M_COUNT).cast::<usize>() = 0;
}

pub(super) unsafe fn map_len(m: *mut u8) -> usize {
    *m.add(M_COUNT).cast::<usize>()
}

/// In-order traversal: `begin()`, `++it` and `end()`.
pub(super) struct MapIter {
    node: *mut u8,
    end: *mut u8,
}

impl MapIter {
    pub unsafe fn new(m: *mut u8) -> MapIter {
        let h = m.add(M_HEADER);
        MapIter { node: *link(h, N_LEFT), end: h }
    }
}

impl Iterator for MapIter {
    /// (key string, value)
    type Item = (*mut u8, *mut J);
    fn next(&mut self) -> Option<Self::Item> {
        if self.node == self.end {
            return None;
        }
        let n = self.node;
        unsafe {
            self.node = rb_increment(n);
            Some((n.add(N_KEY), n.add(N_VALUE).cast()))
        }
    }
}

/// `std::map::operator[](const key_type&)`: `lower_bound`, then, for a new
/// key, `_M_emplace_hint_unique` - the node (80 bytes, then the key's copy)
/// is built before its position is looked up and the tree rebalanced.
pub(super) unsafe fn map_index(m: *mut u8, k: &[u8]) -> *mut J {
    let h = m.add(M_HEADER);
    // lower_bound
    let mut x = *link(h, N_PARENT);
    let mut y = h;
    while !x.is_null() {
        if key(x) >= k {
            y = x;
            x = *link(x, N_LEFT);
        } else {
            x = *link(x, N_RIGHT);
        }
    }
    if y != h && key(y) == k {
        return y.add(N_VALUE).cast();
    }
    let z = operator_new(NODE_SIZE);
    let guard = Block(z, NODE_SIZE);
    std_string_from_bytes(z.add(N_KEY), k);
    core::mem::forget(guard);
    z.add(N_VALUE).cast::<J>().write(J::NULL);
    // The new leaf's place is unique (the key is absent), so the hint
    // search reduces to the plain descent.
    let mut p = h;
    let mut x = *link(h, N_PARENT);
    while !x.is_null() {
        p = x;
        x = if k < key(x) { *link(x, N_LEFT) } else { *link(x, N_RIGHT) };
    }
    let insert_left = p == h || k < key(p);
    rb_insert_and_rebalance(insert_left, z, p, h);
    *m.add(M_COUNT).cast::<usize>() += 1;
    z.add(N_VALUE).cast()
}

/// `_Rb_tree::_M_erase(x)`: right subtree first, then the node (its value,
/// then its key, then the node itself), then down the left spine.
unsafe fn map_erase(mut x: *mut u8) {
    while !x.is_null() {
        map_erase(*link(x, N_RIGHT));
        let y = *link(x, N_LEFT);
        destroy(*x.add(N_VALUE).cast::<J>());
        std_string_dispose(x.add(N_KEY));
        operator_delete(x, NODE_SIZE);
        x = y;
    }
}

/// `std::map::clear()`
unsafe fn map_clear(m: *mut u8) {
    map_erase(*link(m.add(M_HEADER), N_PARENT));
    map_init(m);
}

// ---------------------------------------------------------------------------
// json_value::destroy
// ---------------------------------------------------------------------------

/// Move a container's children onto `stack` (in iteration order) and leave
/// the container empty-handed (`clear()` happens separately).
unsafe fn push_children(stack: &mut VecJ, j: J) {
    if j.t == T_ARRAY {
        let a = j.arr();
        let mut p = (*a).b;
        while p != (*a).e {
            let v = take(p);
            stack.emplace_back(|| v);
            p = p.add(1);
        }
    } else {
        for (_, v) in MapIter::new(j.map()) {
            let v = take(v);
            stack.emplace_back(|| v);
        }
    }
}

/// `~basic_json()` / `json_value::destroy(t)`: containers are flattened onto
/// a local stack first so deep documents do not recurse.
pub(super) unsafe fn destroy(j: J) {
    if j.t == T_ARRAY || j.t == T_OBJECT {
        let mut stack = VecJ::EMPTY;
        if j.t == T_ARRAY {
            stack.reserve((*j.arr()).len());
        } else {
            stack.reserve(map_len(j.map()));
        }
        push_children(&mut stack, j);
        while stack.b != stack.e {
            let cur = take(stack.e.sub(1));
            stack.pop_back();
            if cur.t == T_ARRAY {
                push_children(&mut stack, cur);
                let a = cur.arr();
                (*a).e = (*a).b; // clear(): the moved-from nulls need nothing
            } else if cur.t == T_OBJECT {
                push_children(&mut stack, cur);
                map_clear(cur.map());
            }
            destroy(cur);
        }
        stack.free();
    }
    match j.t {
        T_OBJECT => {
            let m = j.map();
            map_erase(*link(m.add(M_HEADER), N_PARENT));
            operator_delete(m, MAP_SIZE);
        }
        T_ARRAY => {
            let a = j.arr();
            (*a).free();
            operator_delete(a.cast(), VEC_SIZE);
        }
        T_STRING => {
            let s = j.str_ptr();
            std_string_dispose(s);
            operator_delete(s, STRING_SIZE);
        }
        _ => {}
    }
}

