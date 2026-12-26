//! `bson::parse` and `bson::accept`: canonical extended JSON into a `Bson`.
//!
//! The C++ parses with `nlohmann::basic_json<LinearMap>`, whose objects are a
//! `std::vector<std::pair<const std::string, basic_json>>` (24-byte object,
//! 48-byte pairs). `LinearMap::operator[]` always appends, and because the
//! pair is not nothrow-movable (its key is `const`), every reallocation
//! deep-copies the existing pairs (key, then the whole value subtree) before
//! destroying the originals. The parse throws (`allow_exceptions = true`).
//! The DOM is then converted by `dom_elem_to_bson`, which recognises the
//! `$`-keyed "fancy" objects, and destroyed. All of it is mirrored here,
//! including the heap traffic of every `get<std::string>()` copy.
//!
//! ## Pointer terms
//!
//! A *DOM value* is a `J` in a `basic_json<LinearMap>` tree that
//! `parse_k::<LinearMap>` built and that is not destroyed: its string, array
//! and object pointers are live blocks it owns, an object's block is a
//! [`Map`] whose `[b, e)` pairs are constructed, and an array's is a `VecJ`
//! whose `[b, e)` values are DOM values. A [`Dom`] is a borrowed DOM value.
//! *`Bson` storage* is writable, `Bson`-sized memory holding nothing to
//! destroy, which the converters construct a `Bson` in.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use super::exc::{concat, throw_bson_error, throw_type_error, Temp};
use super::value::{
    arr_destroy, arr_init, arr_push_back_move, bson_destroy, bson_move_assign, doc_destroy, doc_index, doc_init,
    doc_new_move, set_ty, val, vchar_from, Bson, BSON_SIZE, DOC_SIZE, T_BINARY, T_DOCUMENT, T_REGEX, T_STRING,
};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::cxx::{noexcept, operator_delete, operator_new};
use crate::libstdcxx::{StdString, StdVec};
use crate::object_id::ObjectIdV;
use crate::serializer::{s_bytes, s_copy_assign, s_move_assign, s_move_construct, s_ptr};
use crate::to_json::dom::{
    destroy_k, take, Block, ObjKind, VecJ, J, STRING_SIZE, T_ARRAY as J_ARRAY, T_BOOLEAN as J_BOOLEAN,
    T_FLOAT as J_FLOAT, T_INTEGER as J_INTEGER, T_NULL as J_NULL, T_OBJECT as J_OBJECT, T_STRING as J_STRING,
    T_UNSIGNED as J_UNSIGNED, VEC_SIZE,
};
use crate::to_json::parse::{accept as json_accept, parse_k, Mode};
use crate::types::{StringData, Timestamp};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::uuid::UuidV;
use core::ffi::c_char;
use core::mem::{offset_of, size_of, MaybeUninit};
use core::ptr::{addr_of_mut, null_mut};

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt24__throw_invalid_argumentPKc"]
    fn throw_invalid_argument(what: *const c_char) -> !;
    #[link_name = "_ZSt20__throw_out_of_rangePKc"]
    fn throw_out_of_range(what: *const c_char) -> !;
}
#[allow(clashing_extern_declarations)]
extern "C" {
    fn __errno_location() -> *mut i32;
    #[link_name = "__isoc23_strtol"]
    fn strtol(s: *const c_char, end: *mut *mut c_char, base: i32) -> i64;
    #[link_name = "__isoc23_strtoll"]
    fn strtoll(s: *const c_char, end: *mut *mut c_char, base: i32) -> i64;
    #[link_name = "__isoc23_strtoul"]
    fn strtoul(s: *const c_char, end: *mut *mut c_char, base: i32) -> u64;
    fn strtod(s: *const c_char, end: *mut *mut c_char) -> f64;
    fn strlen(s: *const c_char) -> usize;
}

const BSON_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/util/bson/bson.cpp\0");
const ERANGE: i32 = 34;

/// `REALM_TERMINATE(msg)` at bson.cpp line `line`; `msg` ends with a NUL.
fn terminate(msg: &'static [u8], line: i64) -> ! {
    assert_eq!(msg.last(), Some(&0));
    let mut empty = [0usize; 2];
    // SAFETY: both strings are NUL-terminated statics and `empty` is a
    // writable (empty) value list.
    unsafe { crate::terminate::terminate(msg.as_ptr(), BSON_CPP.as_ptr(), line, &mut empty) }
}

// ---------------------------------------------------------------------------
// LinearMap<std::string, basic_json>
// ---------------------------------------------------------------------------

/// `std::pair<const std::string, basic_json>`
#[repr(C)]
struct Pair {
    key: StdString,
    value: J,
}
const PAIR: usize = size_of::<Pair>();
const _: () = assert!(PAIR == 48);
const _: () = assert!(offset_of!(Pair, value) == 32);

/// `LinearMap`: its `std::vector<Pair>`.
#[repr(C)]
struct Map {
    b: *mut Pair,
    e: *mut Pair,
    c: *mut Pair,
}
const LINEAR_MAP_SIZE: usize = size_of::<Map>();
const _: () = assert!(LINEAR_MAP_SIZE == 24);

impl Map {
    const EMPTY: Map = Map { b: null_mut(), e: null_mut(), c: null_mut() };
    fn len(&self) -> usize {
        (self.e as usize - self.b as usize) / PAIR
    }
    fn cap_bytes(&self) -> usize {
        self.c as usize - self.b as usize
    }
    /// The constructed pairs.
    ///
    /// # Safety
    ///
    /// `self` is the map of a DOM value.
    unsafe fn pairs(&self) -> &[Pair] {
        if self.b.is_null() {
            return &[];
        }
        // SAFETY: the caller guarantees `[b, e)` are constructed pairs.
        unsafe { core::slice::from_raw_parts(self.b, self.len()) }
    }
}

/// `~pair()`: the value, then the key.
///
/// # Safety
///
/// `p` is a constructed pair, not used again.
unsafe fn pair_destroy(p: *mut Pair) {
    // SAFETY: the caller guarantees a constructed pair.
    unsafe {
        destroy_k::<LinearMap>(take(addr_of_mut!((*p).value)));
        std_string_dispose(addr_of_mut!((*p).key).cast());
    }
}

/// Destroys the pairs in `[b, e)` in order.
///
/// # Safety
///
/// `[b, e)` are constructed pairs, not used again.
unsafe fn destroy_pairs(b: *mut Pair, e: *mut Pair) {
    let mut p = b;
    while p != e {
        // SAFETY: the caller guarantees `p` is constructed; it is in `[b, e)`.
        unsafe {
            pair_destroy(p);
            p = p.add(1);
        }
    }
}

/// Copy-constructs pair `s` at `d`: the key, then the whole value. On unwind
/// the key is destroyed (the pair constructor's member cleanup).
///
/// # Safety
///
/// `s` is a pair of a DOM value and `d` is free pair storage.
unsafe fn pair_copy(d: *mut Pair, s: &Pair) {
    struct Key(*mut u8);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the key was constructed before the guard was made.
            unsafe { std_string_dispose(self.0) }
        }
    }
    // SAFETY: the caller guarantees `d` is free storage and `s` a DOM pair.
    unsafe {
        let key = addr_of_mut!((*d).key).cast::<u8>();
        std_string_from_bytes(key, s.key.as_bytes());
        let g = Key(key);
        addr_of_mut!((*d).value).write(json_copy(s.value));
        core::mem::forget(g);
    }
}

/// Unwind cleanup for `json_copy`'s object branch: the vector's completed
/// pairs in order and its buffer, then the `create` block.
struct ObjCopyGuard(*mut Map);
impl Drop for ObjCopyGuard {
    fn drop(&mut self) {
        // SAFETY: the guard owns the map block, whose `[b, e)` pairs are
        // complete copies and whose buffer (if any) is `cap_bytes` long.
        unsafe {
            let m = &*self.0;
            destroy_pairs(m.b, m.e);
            if !m.b.is_null() {
                operator_delete(m.b.cast(), m.cap_bytes());
            }
            operator_delete(self.0.cast(), LINEAR_MAP_SIZE);
        }
    }
}
/// Unwind cleanup for `json_copy`'s array branch: the completed elements in
/// order, the buffer, then the `create` block.
struct ArrCopyGuard(*mut VecJ);
impl Drop for ArrCopyGuard {
    fn drop(&mut self) {
        // SAFETY: the guard owns the vector block, whose `[b, e)` values are
        // complete copies and whose buffer (if any) is `[b, c)`.
        unsafe {
            let a = self.0;
            let mut p = (*a).b;
            while p != (*a).e {
                destroy_k::<LinearMap>(take(p));
                p = p.add(1);
            }
            if !(*a).b.is_null() {
                operator_delete((*a).b.cast(), (*a).c as usize - (*a).b as usize);
            }
            operator_delete(a.cast(), VEC_SIZE);
        }
    }
}

/// `basic_json(const basic_json&)`: containers are deep-copied, each through
/// `create<T>(const T&)` (the block, then the copy constructor).
///
/// # Safety
///
/// `src` is a DOM value.
unsafe fn json_copy(src: J) -> J {
    match src.t {
        // SAFETY: `src` is a DOM object, so its map's pairs are constructed;
        // the new block and buffer are fresh, and every pair is complete
        // before `e` moves past it.
        J_OBJECT => unsafe {
            let m = operator_new(LINEAR_MAP_SIZE).cast::<Map>();
            m.write(Map::EMPTY);
            let g = ObjCopyGuard(m);
            let sm = &*src.map().cast::<Map>();
            let n = sm.len();
            if n != 0 {
                let p = operator_new(n * PAIR).cast::<Pair>();
                (*m).b = p;
                (*m).e = p;
                (*m).c = p.add(n);
                for s in sm.pairs() {
                    pair_copy((*m).e, s);
                    (*m).e = (*m).e.add(1);
                }
            }
            core::mem::forget(g);
            J { t: J_OBJECT, v: m as u64 }
        },
        // SAFETY: as for objects, with values in place of pairs.
        J_ARRAY => unsafe {
            let a = operator_new(VEC_SIZE).cast::<VecJ>();
            a.write(VecJ::EMPTY);
            let g = ArrCopyGuard(a);
            let sa = src.arr();
            let n = (*sa).len();
            if n != 0 {
                let p = operator_new(n * 16).cast::<J>();
                (*a).b = p;
                (*a).e = p;
                (*a).c = p.add(n);
                let mut s = (*sa).b;
                while s != (*sa).e {
                    *(*a).e = json_copy(*s);
                    (*a).e = (*a).e.add(1);
                    s = s.add(1);
                }
            }
            core::mem::forget(g);
            J { t: J_ARRAY, v: a as u64 }
        },
        // SAFETY: a fresh block, freed by the guard if the copy throws; the
        // source string is the DOM value's own.
        J_STRING => unsafe {
            let s = operator_new(STRING_SIZE);
            let g = Block(s, STRING_SIZE);
            std_string_from_bytes(s, src.str_bytes());
            core::mem::forget(g);
            J { t: J_STRING, v: s as u64 }
        },
        _ => src,
    }
}

/// Unwind cleanup for a `LinearMap` reallocation (`_M_realloc_insert`):
/// the completed copies in order (`uninitialized_copy`'s rollback), the new
/// element, then the new block. The map keeps its old buffer.
struct ReallocGuard {
    p: *mut Pair,
    bytes: usize,
    slot: *mut Pair,
    done: *mut Pair,
}
impl Drop for ReallocGuard {
    fn drop(&mut self) {
        // SAFETY: `[p, done)` are complete copies, `slot` is null or the
        // constructed new pair, and `p` is the new block of `bytes`.
        unsafe {
            destroy_pairs(self.p, self.done);
            if !self.slot.is_null() {
                pair_destroy(self.slot);
            }
            operator_delete(self.p.cast(), self.bytes);
        }
    }
}

/// bson.cpp's `LinearMap`: a vector of pairs, appended to by `operator[]`.
pub(crate) struct LinearMap;

impl ObjKind for LinearMap {
    const SIZE: usize = LINEAR_MAP_SIZE;
    /// # Safety
    ///
    /// `m` is writable map storage.
    unsafe fn init(m: *mut u8) {
        // SAFETY: the caller guarantees `m` is writable map storage.
        unsafe { m.cast::<Map>().write(Map::EMPTY) }
    }
    /// # Safety
    ///
    /// `m` is a constructed map.
    unsafe fn len(m: *mut u8) -> usize {
        // SAFETY: the caller guarantees `m` is a constructed map.
        unsafe { &*m.cast::<Map>() }.len()
    }
    /// `_elems.emplace_back(k, V()).second`. On reallocation the new pair is
    /// built first, then the old pairs are copied (not moved) in order and
    /// destroyed in order, then the old block is freed.
    ///
    /// # Safety
    ///
    /// `m` is the constructed map of a DOM value under construction.
    unsafe fn index(m: *mut u8, k: &[u8]) -> *mut J {
        let m = m.cast::<Map>();
        // SAFETY: the caller guarantees `m`; a spare slot (`e != c`) is free
        // pair storage; a new block holds `new_cap` pairs, of which `slot`
        // and `[p, done)` are constructed as the guard records them; the
        // old pairs are destroyed only after every copy succeeded.
        unsafe {
            let (b, e, c) = ((*m).b, (*m).e, (*m).c);
            if e != c {
                std_string_from_bytes(addr_of_mut!((*e).key).cast(), k);
                addr_of_mut!((*e).value).write(J::NULL);
                (*m).e = e.add(1);
                return addr_of_mut!((*e).value);
            }
            let n = (*m).len();
            let new_cap = if n == 0 { 1 } else { 2 * n };
            let p = operator_new(new_cap * PAIR).cast::<Pair>();
            let slot = p.add(n);
            let mut g = ReallocGuard { p, bytes: new_cap * PAIR, slot: null_mut(), done: p };
            std_string_from_bytes(addr_of_mut!((*slot).key).cast(), k);
            addr_of_mut!((*slot).value).write(J::NULL);
            g.slot = slot;
            for s in (*m).pairs() {
                pair_copy(g.done, s);
                g.done = g.done.add(1);
            }
            core::mem::forget(g);
            destroy_pairs(b, e);
            if !b.is_null() {
                operator_delete(b.cast(), c as usize - b as usize);
            }
            (*m).b = p;
            (*m).e = p.add(n + 1);
            (*m).c = p.add(new_cap);
            addr_of_mut!((*slot).value)
        }
    }
    /// # Safety
    ///
    /// `m` is the constructed map of a DOM value being destroyed.
    unsafe fn take_values(m: *mut u8, stack: &mut VecJ) {
        let m = m.cast::<Map>();
        // SAFETY: the caller guarantees `[b, e)` are constructed pairs; each
        // value is moved out (left null) onto the stack.
        unsafe {
            let mut p = (*m).b;
            while p != (*m).e {
                let v = take(addr_of_mut!((*p).value));
                stack.emplace_back(|| v);
                p = p.add(1);
            }
        }
    }
    /// # Safety
    ///
    /// `m` is a constructed map.
    unsafe fn clear(m: *mut u8) {
        let m = m.cast::<Map>();
        // SAFETY: the caller guarantees `[b, e)` are constructed pairs.
        unsafe {
            destroy_pairs((*m).b, (*m).e);
            (*m).e = (*m).b;
        }
    }
    /// # Safety
    ///
    /// `m` is a constructed map, not used again.
    unsafe fn drop_contents(m: *mut u8) {
        // SAFETY: the caller guarantees `m`; after `clear` only the buffer
        // (if any) is left.
        unsafe {
            Self::clear(m);
            let m = &*m.cast::<Map>();
            if !m.b.is_null() {
                operator_delete(m.b.cast(), m.cap_bytes());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reading the DOM
// ---------------------------------------------------------------------------

/// A borrowed DOM value.
#[derive(Clone, Copy)]
struct Dom<'a>(&'a J);
impl<'a> Dom<'a> {
    /// # Safety
    ///
    /// `j` is a DOM value that is not destroyed or changed while the `Dom`
    /// (or anything read from it) is used.
    unsafe fn new(j: &'a J) -> Dom<'a> {
        Dom(j)
    }
    fn t(self) -> u8 {
        self.0.t
    }
    fn v(self) -> u64 {
        self.0.v
    }
    fn str_bytes(self) -> &'a [u8] {
        assert_eq!(self.t(), J_STRING);
        // SAFETY: a DOM string's pointer is its live `std::string`.
        unsafe { &*self.0.str_ptr().cast::<StdString>() }.as_bytes()
    }
    fn map(self) -> &'a Map {
        assert_eq!(self.t(), J_OBJECT);
        // SAFETY: a DOM object's pointer is its live map block.
        unsafe { &*self.0.map().cast::<Map>() }
    }
    /// An object's members, in order.
    fn pairs(self) -> impl Iterator<Item = (&'a [u8], Dom<'a>)> {
        // SAFETY: the map of a DOM value; its values are DOM values too.
        unsafe { self.map().pairs() }.iter().map(|p| (p.key.as_bytes(), Dom(&p.value)))
    }
    /// An array's elements, in order.
    fn elems(self) -> &'a [J] {
        assert_eq!(self.t(), J_ARRAY);
        // SAFETY: a DOM array's pointer is its live vector, whose `[b, e)`
        // values are constructed.
        unsafe {
            let a = &*self.0.arr();
            if a.b.is_null() {
                &[]
            } else {
                core::slice::from_raw_parts(a.b, a.len())
            }
        }
    }
    /// `basic_json::size()`
    fn size(self) -> usize {
        match self.t() {
            J_NULL => 0,
            J_OBJECT => self.map().len(),
            J_ARRAY => self.elems().len(),
            _ => 1,
        }
    }
}

/// `basic_json::type_name()`
fn type_name(t: u8) -> &'static [u8] {
    match t {
        J_NULL => b"null",
        J_OBJECT => b"object",
        J_ARRAY => b"array",
        J_STRING => b"string",
        J_BOOLEAN => b"boolean",
        8 => b"binary",
        9 => b"discarded",
        _ => b"number",
    }
}

/// `JSON_THROW(type_error::create(302, concat(what, j.type_name()), &j))`
fn throw_302(what: &[u8], j: Dom) -> ! {
    let mut msg = core::pin::pin!(Temp::unbuilt());
    // SAFETY: `msg` is unbuilt storage that `concat` constructs a string in;
    // it is not moved before it is read.
    unsafe {
        concat(msg.as_mut().p(), &[what, type_name(j.t())]);
        throw_type_error(302, msg.bytes())
    }
}

// ---------------------------------------------------------------------------
// Local std::string helpers
// ---------------------------------------------------------------------------

/// A local `std::string`, disposed when dropped (never moved once built).
struct LStr([u64; 4]);
impl LStr {
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    /// # Safety
    ///
    /// A string is constructed in `self` and it has not moved since.
    unsafe fn bytes(&mut self) -> &[u8] {
        // SAFETY: the caller guarantees a constructed string.
        unsafe { s_bytes(self.p()) }
    }
}
impl Drop for LStr {
    fn drop(&mut self) {
        // SAFETY: every `LStr` is constructed in place right after it is
        // made, before anything can unwind, and is dropped once.
        unsafe { std_string_dispose(self.p()) }
    }
}

/// `let s = j.get<std::string>();`: a default-constructed local string
/// (built in place, and never moved: its pointer refers into itself), then
/// the type check and the copy assignment (`_M_assign`, which grows through
/// `_M_create`'s doubling).
macro_rules! get_string {
    ($s:ident, $j:expr) => {
        let mut $s = LStr([0; 4]);
        // SAFETY: `$s` is free string storage, constructed here in place.
        unsafe { std_string_from_bytes($s.p(), b"") };
        get_string_into(&mut $s, $j);
        let $s = &mut $s;
    };
}

fn get_string_into(s: &mut LStr, j: Dom) {
    if j.t() != J_STRING {
        throw_302(b"type must be string, but is ", j);
    }
    // SAFETY: `s` holds a constructed string (`get_string!`).
    unsafe { s_copy_assign(s.p(), j.str_bytes()) };
}

/// An `std::optional<std::string>`, destroyed (if engaged) when dropped.
struct OptStr([u64; 4], bool);
impl OptStr {
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    /// `opt = std::move(s)`
    fn assign_move(&mut self, s: &mut LStr) {
        // SAFETY: `s` holds a constructed string (`get_string!`), and
        // `self` holds one exactly when engaged.
        unsafe {
            if self.1 {
                s_move_assign(self.p(), s.p());
            } else {
                s_move_construct(self.p(), s.p());
                self.1 = true;
            }
        }
    }
}
impl Drop for OptStr {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: an engaged optional holds a constructed string.
            unsafe { std_string_dispose(self.p()) }
        }
    }
}

/// An `std::vector<char>` (or an engaged `std::optional` of one), freed
/// when dropped.
struct VChar(StdVec<u8>);
impl VChar {
    fn bytes(&self) -> &[u8] {
        self.0.as_slice()
    }
    fn free(&mut self) {
        if !self.0.begin().is_null() {
            // SAFETY: a non-null buffer is the vector's own block of
            // `capacity_bytes`, freed once (the vector is reset below).
            unsafe { operator_delete(self.0.begin(), self.0.capacity_bytes()) };
        }
        self.0 = StdVec::EMPTY;
    }
}
impl Drop for VChar {
    fn drop(&mut self) {
        self.free()
    }
}

/// `std::optional<std::vector<char>>`
#[repr(C)]
struct OptVChar {
    v: StdVec<u8>,
    engaged: bool,
}
const _: () = assert!(size_of::<OptVChar>() == L::OptionalVectorChar_SIZE);
const _: () = assert!(offset_of!(OptVChar, engaged) == L::OptionalVectorChar_engaged);

/// libstdc++'s `__stoa` errno discipline around a `strto*` call: `errno` is
/// zeroed first and restored if the call left it zero.
///
/// # Safety
///
/// `s` holds a constructed string, and `conv` only reads the NUL-terminated
/// string it is given and writes the end pointer.
unsafe fn stoa<T>(
    s: &mut LStr,
    name: &'static [u8],
    conv: impl FnOnce(*const c_char, *mut *mut c_char) -> T,
    out_of_range: impl FnOnce(&T) -> bool,
) -> T {
    // SAFETY: `__errno_location` is this thread's errno; `s` holds a
    // constructed (NUL-terminated) string; `name` is a NUL-terminated static.
    unsafe {
        let errno = __errno_location();
        let saved = *errno;
        *errno = 0;
        let p = s_ptr(s.p()) as *const c_char;
        let mut end: *mut c_char = null_mut();
        let v = conv(p, &mut end);
        if core::ptr::eq(end, p) {
            if *errno == 0 {
                *errno = saved;
            }
            throw_invalid_argument(name.as_ptr().cast());
        }
        if *errno == ERANGE || out_of_range(&v) {
            if *errno == 0 {
                *errno = saved;
            }
            throw_out_of_range(name.as_ptr().cast());
        }
        if *errno == 0 {
            *errno = saved;
        }
        v
    }
}

// ---------------------------------------------------------------------------
// dom_elem_to_bson
// ---------------------------------------------------------------------------

/// A local `BsonArray` destroyed on unwind.
struct ArrLocal([u64; 3]);
impl Drop for ArrLocal {
    fn drop(&mut self) {
        // SAFETY: the array is initialized right after the local is made,
        // and moved-from (still valid) once its value is taken.
        unsafe { arr_destroy(self.0.as_mut_ptr().cast()) }
    }
}
/// A local `BsonDocument` destroyed when dropped.
struct DocLocal([u64; DOC_SIZE / 8]);
impl Drop for DocLocal {
    fn drop(&mut self) {
        // SAFETY: as for `ArrLocal`.
        unsafe { doc_destroy(self.0.as_mut_ptr().cast()) }
    }
}
/// Zeroed storage for a `Bson` temporary that is built in place (an
/// all-zero `Bson` is null). It never moves once its address is taken.
struct TmpSlot([u64; BSON_SIZE / 8]);
impl TmpSlot {
    fn zeroed() -> Self {
        TmpSlot([0; BSON_SIZE / 8])
    }
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
/// Owns a constructed in-place `Bson` temporary: destroys it when dropped,
/// on the normal path or on unwind. Holds only the address, so dropping the
/// guard never moves the value.
struct TmpGuard(*mut u8);
impl Drop for TmpGuard {
    fn drop(&mut self) {
        // SAFETY: the guard is made only once the temporary is constructed.
        unsafe { bson_destroy(self.0) }
    }
}

/// Constructs the trivially copyable `b` in `out`.
///
/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn put(out: *mut u8, b: Bson) {
    // SAFETY: the caller guarantees `out` is writable `Bson` storage.
    unsafe { out.cast::<Bson>().write(b) }
}

/// `dom_elem_to_bson(json)` into `out`.
///
/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn dom_elem_to_bson(out: *mut u8, j: Dom) {
    match j.t() {
        // SAFETY: the caller guarantees `out`.
        J_NULL => unsafe { put(out, Bson::null()) },
        J_STRING => {
            // Bson(json.get<std::string>()): the temporary is moved from.
            get_string!(s, j);
            // SAFETY: `out` is `Bson` storage and `s` a constructed string.
            unsafe {
                set_ty(out, T_STRING);
                s_move_construct(val(out), s.p());
            }
        }
        // SAFETY: see above.
        J_BOOLEAN => unsafe { put(out, Bson::boolean(j.v() as u8 != 0)) },
        // SAFETY: see above.
        J_INTEGER => unsafe { put(out, Bson::int64(j.v() as i64)) },
        J_UNSIGNED => {
            let v = j.v();
            let b = if v <= i64::MAX as u64 { Bson::int64(v as i64) } else { Bson::double(v as f64) };
            // SAFETY: see above.
            unsafe { put(out, b) }
        }
        // SAFETY: see above.
        J_FLOAT => unsafe { put(out, Bson::double(f64::from_bits(j.v()))) },
        // SAFETY: see above.
        J_OBJECT => unsafe { dom_obj_to_bson(out, j) },
        J_ARRAY => {
            let mut arr = ArrLocal([0; 3]);
            let a = arr.0.as_mut_ptr().cast::<u8>();
            // SAFETY: `a` is free array storage.
            unsafe { arr_init(a) };
            for e in j.elems() {
                let mut tmp = TmpSlot::zeroed();
                // SAFETY: `e` is an element of a DOM array, and `tmp` is
                // `Bson` storage. Once constructed the temporary is destroyed
                // at the end of the full expression, or on unwind if the
                // insertion throws.
                unsafe {
                    dom_elem_to_bson(tmp.p(), Dom::new(e));
                    let tmp = TmpGuard(tmp.p());
                    arr_push_back_move(a, tmp.0);
                    drop(tmp);
                }
            }
            // Bson(BsonArray&&): the type, then `new BsonArray(std::move(out))`.
            // SAFETY: `out` is `Bson` storage and `a` a constructed array.
            unsafe {
                set_ty(out, super::value::T_ARRAY);
                *(val(out) as *mut *mut u8) = noexcept(|| super::value::arr_new_move(a));
            }
        }
        // `binary` cannot come out of the parser.
        9 => terminate(b"should never see discarded\0", 633),
        _ => terminate(b"unknown json value type\0", 635),
    }
}

type FancyParser = unsafe fn(*mut u8, Dom);

/// `bson_fancy_parsers`, sorted by key.
const FANCY: [(&[u8], FancyParser); 12] = [
    (b"$binary", parse_binary),
    (b"$date", parse_date),
    (b"$maxKey", parse_max_key),
    (b"$minKey", parse_min_key),
    (b"$numberDecimal", parse_number_decimal),
    (b"$numberDouble", parse_number_double),
    (b"$numberInt", parse_number_int),
    (b"$numberLong", parse_number_long),
    (b"$oid", parse_oid),
    (b"$regularExpression", parse_regular_expression),
    (b"$timestamp", parse_timestamp),
    (b"$uuid", parse_uuid),
];

fn find_fancy(key: &[u8]) -> Option<FancyParser> {
    FANCY.iter().find(|(k, _)| *k == key).map(|(_, f)| *f)
}

/// `dom_obj_to_bson(json)` into `out`.
///
/// # Safety
///
/// `out` is `Bson` storage and `j` an object.
unsafe fn dom_obj_to_bson(out: *mut u8, j: Dom) {
    let n = j.size();
    if n == 1 || n == 2 {
        let (key, value) = j.pairs().next().unwrap();
        // `key[0]` of an empty key is the terminating NUL.
        if key.first() == Some(&b'$') {
            if let Some(f) = find_fancy(key) {
                // A one-member object passes its value, a two-member one
                // passes itself.
                // SAFETY: the caller guarantees `out`.
                unsafe { f(out, if n == 1 { value } else { j }) };
                return;
            }
        }
    }
    let mut doc = DocLocal([0; DOC_SIZE / 8]);
    let d = doc.0.as_mut_ptr().cast::<u8>();
    // SAFETY: `d` is free document storage.
    unsafe { doc_init(d) };
    for (k, v) in j.pairs() {
        // out[k] = dom_elem_to_bson(v): the right side first.
        let mut tmp = TmpSlot::zeroed();
        // SAFETY: `tmp` is `Bson` storage, guarded once constructed; `d` is
        // a constructed document, whose slot for `k` is then move-assigned.
        unsafe {
            dom_elem_to_bson(tmp.p(), v);
            let tmp = TmpGuard(tmp.p());
            let slot = doc_index(d, k);
            bson_move_assign(slot, tmp.0);
            drop(tmp);
        }
    }
    // `return out;`: Bson(BsonDocument&&), then the moved-from local dies.
    // SAFETY: `out` is `Bson` storage and `d` a constructed document.
    unsafe {
        set_ty(out, T_DOCUMENT);
        *(val(out) as *mut *mut u8) = noexcept(|| doc_new_move(d));
    }
}

// ---------------------------------------------------------------------------
// The fancy parsers (each: `out` is `Bson` storage)
// ---------------------------------------------------------------------------

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_binary(out: *mut u8, j: Dom) {
    let mut base64 = VChar(StdVec::EMPTY);
    let mut has_base64 = false;
    let mut sub_type: Option<u8> = None;
    if j.size() != 2 {
        throw_bson_error(b"invalid extended json $binary");
    }
    // Only an object's items can have these keys (an array's are indices,
    // a scalar's is empty).
    if j.t() == J_OBJECT {
        for (k, v) in j.pairs() {
            if k == b"base64" {
                get_string!(s, v);
                // base64.emplace(str.begin(), str.end())
                base64.free();
                // SAFETY: `base64` holds no buffer after `free`; `s` holds a
                // constructed string.
                unsafe { vchar_from((&raw mut base64.0).cast(), s.bytes()) };
                has_base64 = true;
            } else if k == b"subType" {
                get_string!(s, v);
                // SAFETY: `s` holds a constructed string; `strtoul` reads it.
                let r = unsafe { stoa(s, b"stoul\0", |p, e| strtoul(p, e, 16), |_| false) };
                sub_type = Some(r as u8);
            }
        }
    }
    if !has_base64 || sub_type.is_none() {
        throw_bson_error(b"invalid extended json $binary");
    }
    let mut dec = MaybeUninit::<OptVChar>::uninit();
    let b = base64.bytes();
    // SAFETY: `dec` is writable optional storage, which the decoder fills
    // (engaged or not); `b` is readable.
    let dec = unsafe {
        crate::base64::base64_decode_to_vector(dec.as_mut_ptr().cast(), base64.0.begin(), b.len());
        dec.assume_init()
    };
    if !dec.engaged {
        throw_bson_error(b"Invalid base64 in $binary");
    }
    let decoded = VChar(dec.v);
    if sub_type == Some(0x04) {
        // std::copy_n(decoded->data(), 16, bytes.begin()): no size check,
        // as in the C++.
        let mut u = [0u8; 16];
        for (i, x) in u.iter_mut().enumerate() {
            // SAFETY: none, as in the C++: a shorter payload reads past the
            // vector (mirrored deliberately).
            *x = unsafe { core::ptr::read_volatile(decoded.0.begin().add(i)) };
        }
        // SAFETY: the caller guarantees `out`.
        unsafe { put(out, Bson::uuid(u)) };
    } else {
        // There is no Bson(std::vector<char>&&): the vector is copied.
        // Bson(const std::vector<char>&) is noexcept.
        // SAFETY: the caller guarantees `out`.
        unsafe {
            set_ty(out, T_BINARY);
            noexcept(|| vchar_from(val(out), decoded.bytes()));
        }
    }
    drop(decoded);
    drop(base64);
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_date(out: *mut u8, j: Dom) {
    // dom_elem_to_bson(json).operator int64_t(): the (debug-only) type
    // assert is compiled out, so the union's first word is read regardless.
    let mut tmp = TmpSlot::zeroed();
    // SAFETY: `tmp` is zeroed `Bson` storage, so its first union word is
    // initialized whatever member the conversion constructs; it is guarded
    // once constructed.
    let millis = unsafe {
        dom_elem_to_bson(tmp.p(), j);
        let tmp = TmpGuard(tmp.p());
        let millis = *(val(tmp.0) as *const i64);
        drop(tmp);
        millis
    };
    // `(millis % 1000) * 1'000'000` is evaluated in 32 bits.
    let ts = Timestamp {
        seconds: millis / 1000,
        nanoseconds: ((millis % 1000) as i32).wrapping_mul(1_000_000),
        is_null: false,
    };
    // SAFETY: the caller guarantees `out`.
    unsafe { put(out, Bson::datetime(ts)) };
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_max_key(out: *mut u8, _j: Dom) {
    // SAFETY: the caller guarantees `out`.
    unsafe { put(out, Bson::max_key()) };
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_min_key(out: *mut u8, _j: Dom) {
    // SAFETY: the caller guarantees `out`.
    unsafe { put(out, Bson::min_key()) };
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_number_decimal(out: *mut u8, j: Dom) {
    get_string!(s, j);
    let mut d = Decimal128 { w: [0; 2] };
    // SAFETY: `s` holds a constructed string, read by the constructor,
    // which writes `d`; the caller guarantees `out`.
    unsafe {
        let b = s.bytes();
        crate::decimal128::ctor_string_c1(&mut d, StringData { data: b.as_ptr(), size: b.len() });
        put(out, Bson::decimal(d));
    }
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_number_double(out: *mut u8, j: Dom) {
    get_string!(s, j);
    // SAFETY: `s` holds a constructed string; `strtod` reads it. The caller
    // guarantees `out`.
    unsafe {
        let v = stoa(s, b"stod\0", |p, e| strtod(p, e), |_| false);
        put(out, Bson::double(v));
    }
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_number_int(out: *mut u8, j: Dom) {
    get_string!(s, j);
    // SAFETY: as in `parse_number_double`.
    unsafe {
        let v = stoa(s, b"stoi\0", |p, e| strtol(p, e, 10), |v| *v < i32::MIN as i64 || *v > i32::MAX as i64);
        put(out, Bson::int32(v as i32));
    }
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_number_long(out: *mut u8, j: Dom) {
    get_string!(s, j);
    // SAFETY: as in `parse_number_double`.
    unsafe {
        let v = stoa(s, b"stoll\0", |p, e| strtoll(p, e, 10), |_| false);
        put(out, Bson::int64(v));
    }
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_oid(out: *mut u8, j: Dom) {
    // ObjectId(json.get<std::string>().c_str()): StringData(const char*)
    // stops at the first NUL.
    get_string!(s, j);
    let mut oid = ObjectIdV { bytes: [0; 12] };
    // SAFETY: `s` holds a constructed (NUL-terminated) string; the
    // constructor reads `size` bytes of it and writes `oid`. The caller
    // guarantees `out`.
    unsafe {
        let p = s_ptr(s.p());
        let sd = StringData { data: p, size: strlen(p.cast()) };
        crate::object_id::ctor_from_string_c1(&mut oid, sd);
        put(out, Bson::object_id(oid.bytes));
    }
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_regular_expression(out: *mut u8, j: Dom) {
    let mut pattern = OptStr([0; 4], false);
    let mut options = OptStr([0; 4], false);
    if j.size() != 2 {
        throw_bson_error(b"invalid extended json $binary");
    }
    if j.t() == J_OBJECT {
        for (k, v) in j.pairs() {
            if k == b"pattern" {
                get_string!(s, v);
                pattern.assign_move(s);
            } else if k == b"options" {
                get_string!(s, v);
                options.assign_move(s);
            }
        }
    }
    if !pattern.1 || !options.1 {
        throw_bson_error(b"invalid extended json $binary");
    }
    // RegularExpression(std::move(*pattern), std::move(*options)): the
    // by-value pattern parameter is moved into, and dies (after the
    // temporary) at the end of the statement.
    let mut param = LStr([0; 4]);
    let mut re = [0u64; 5];
    let rp = re.as_mut_ptr().cast::<u8>();
    // SAFETY: both optionals are engaged; `param` is constructed in place
    // from the pattern before anything can unwind; `re` is free
    // `RegularExpression` storage, constructed by `regex_c1_str` and then
    // copied (noexcept) into `out`, which the caller guarantees.
    unsafe {
        s_move_construct(param.p(), pattern.p());
        crate::bson_regex::regex_c1_str(rp, param.p(), options.p());
        // Bson(const RegularExpression&): a copy, noexcept.
        set_ty(out, T_REGEX);
        noexcept(|| std_string_from_bytes(val(out), s_bytes(rp)));
        *(val(out).add(32) as *mut i32) = *(rp.add(32) as *const i32);
        std_string_dispose(rp);
    }
    // Then the parameter, `options` and `pattern`, at the end of scope.
}

/// `v.get<uint32_t>()`: `from_json` for arithmetic types (booleans
/// included), with C++'s truncating conversions.
fn get_u32(j: Dom) -> u32 {
    match j.t() {
        J_UNSIGNED | J_INTEGER => j.v() as u32,
        J_FLOAT => {
            // cvttsd2si into a 64-bit register, then the low half.
            let d = f64::from_bits(j.v());
            // SAFETY: SSE2 is part of the x86_64 baseline.
            unsafe { core::arch::x86_64::_mm_cvttsd_si64(core::arch::x86_64::_mm_set_sd(d)) as u32 }
        }
        J_BOOLEAN => j.v() as u8 as u32,
        _ => throw_302(b"type must be number, but is ", j),
    }
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_timestamp(out: *mut u8, j: Dom) {
    let mut t: Option<u32> = None;
    let mut i: Option<u32> = None;
    if j.size() != 2 {
        throw_bson_error(b"invalid extended json $timestamp");
    }
    if j.t() == J_OBJECT {
        for (k, v) in j.pairs() {
            if k == b"t" {
                t = Some(get_u32(v));
            } else if k == b"i" {
                i = Some(get_u32(v));
            }
        }
    }
    let (Some(t), Some(i)) = (t, i) else {
        throw_bson_error(b"invalid extended json $timestamp");
    };
    // SAFETY: the caller guarantees `out`.
    unsafe { put(out, Bson::timestamp([t, i])) };
}

/// # Safety
///
/// `out` is `Bson` storage.
unsafe fn parse_uuid(out: *mut u8, j: Dom) {
    get_string!(s, j);
    let mut u = UuidV { bytes: [0; 16] };
    // SAFETY: `s` holds a constructed string, read by the constructor,
    // which writes `u`. The caller guarantees `out`.
    unsafe {
        let b = s.bytes();
        crate::uuid::ctor_c1(&mut u, StringData { data: b.as_ptr(), size: b.len() });
        put(out, Bson::uuid(u.bytes));
    }
}

// ---------------------------------------------------------------------------
// Exports
// ---------------------------------------------------------------------------

/// `Json::parse`'s local `result`, destroyed on the way out (or unwind).
struct Result(J);
impl Drop for Result {
    fn drop(&mut self) {
        // ~basic_json() is noexcept.
        // SAFETY: `self.0` is null or the DOM the parser built, destroyed once.
        noexcept(|| unsafe { destroy_k::<LinearMap>(take(&mut self.0)) })
    }
}

/// # Safety
///
/// `p` is readable for `n` bytes (or `n == 0`), for `'a`.
unsafe fn span<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if n == 0 {
        &[]
    } else {
        // SAFETY: the caller guarantees `n` readable bytes at `p`.
        unsafe { core::slice::from_raw_parts(p, n) }
    }
}

/// `Bson parse(util::Span<const char> json)`:
/// `dom_elem_to_bson(Json::parse(json))`.
///
/// # Safety
///
/// `out` is `Bson` storage and `p` is readable for `n` bytes.
#[export_name = "_ZN5realm4bson5parseENS_4util4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn bson_parse(out: *mut u8, p: *const u8, n: usize) -> *mut u8 {
    let mut result = Result(J::NULL);
    // SAFETY: the caller guarantees the span and `out`; `result` holds the
    // DOM the parser built until it is dropped.
    unsafe {
        parse_k::<LinearMap>(span(p, n), &mut result.0, Mode::DomThrow);
        dom_elem_to_bson(out, Dom::new(&result.0));
    }
    drop(result);
    out
}

/// `bool accept(util::Span<const char> json) noexcept`
///
/// # Safety
///
/// `p` is readable for `n` bytes.
#[export_name = "_ZN5realm4bson6acceptENS_4util4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C" fn bson_accept(p: *const u8, n: usize) -> bool {
    // SAFETY: the caller guarantees the span, which `accept` only reads.
    unsafe { json_accept(span(p, n)) }
}
