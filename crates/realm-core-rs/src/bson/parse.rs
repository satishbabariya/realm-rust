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

use super::exc::{concat, throw_bson_error, throw_type_error, Temp};
use super::value::{
    arr_destroy, arr_init, arr_push_back_move, bson_destroy, bson_move_assign, doc_destroy, doc_index, doc_init,
    doc_new_move, set_ty, val, vchar_from, BSON_SIZE, DOC_SIZE, T_BINARY, T_BOOL, T_DATETIME, T_DECIMAL128,
    T_DOCUMENT, T_DOUBLE, T_INT32, T_INT64, T_MAX_KEY, T_MIN_KEY, T_NULL, T_OBJECT_ID, T_REGEX, T_STRING,
    T_TIMESTAMP, T_UUID,
};
use crate::cxx::{operator_delete, operator_new};
use crate::serializer::{s_bytes, s_copy_assign, s_move_assign, s_move_construct, s_ptr};
use crate::to_json::dom::{
    destroy_k, take, Block, ObjKind, VecJ, J, STRING_SIZE, T_ARRAY as J_ARRAY, T_BOOLEAN as J_BOOLEAN,
    T_FLOAT as J_FLOAT, T_INTEGER as J_INTEGER, T_NULL as J_NULL, T_OBJECT as J_OBJECT, T_STRING as J_STRING,
    T_UNSIGNED as J_UNSIGNED, VEC_SIZE,
};
use crate::to_json::parse::{accept as json_accept, parse_k, Mode};
use crate::unicode::{std_string_dispose, std_string_from_bytes, StringDataV};
use core::ffi::c_char;
use core::ptr::null_mut;

#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZN5realm10Decimal128C1ENS_10StringDataE"]
    fn decimal128_from_sd(this: *mut u8, data: *const u8, size: usize);
    #[link_name = "_ZN5realm8ObjectIdC1ENS_10StringDataE"]
    fn object_id_from_sd(this: *mut u8, sd: StringDataV);
    #[link_name = "_ZN5realm4UUIDC1ENS_10StringDataE"]
    fn uuid_from_sd(this: *mut u8, sd: StringDataV);
    #[link_name = "_ZN5realm4bson17RegularExpressionC1ENSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEERKS7_"]
    fn regex_ctor(this: *mut u8, pattern: *mut u8, options: *const u8);
    #[link_name = "_ZN5realm4util23base64_decode_to_vectorENS0_4SpanIKcLm18446744073709551615EEE"]
    fn base64_decode_to_vector(out: *mut u8, p: *const u8, n: usize) -> *mut u8;
    #[link_name = "_ZSt24__throw_invalid_argumentPKc"]
    fn throw_invalid_argument(what: *const c_char) -> !;
    #[link_name = "_ZSt20__throw_out_of_rangePKc"]
    fn throw_out_of_range(what: *const c_char) -> !;
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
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

unsafe fn terminate(msg: &'static [u8], line: i64) -> ! {
    let mut empty = [0usize; 2];
    util_terminate(msg.as_ptr(), BSON_CPP.as_ptr(), line, &mut empty)
}

// ---------------------------------------------------------------------------
// LinearMap<std::string, basic_json>
// ---------------------------------------------------------------------------

const PAIR: usize = 48;
const PAIR_VALUE: usize = 32;
const LINEAR_MAP_SIZE: usize = 24;

unsafe fn rd(p: *const u8, off: usize) -> *mut u8 {
    *(p.add(off) as *const *mut u8)
}
unsafe fn wr(p: *mut u8, off: usize, v: *mut u8) {
    *(p.add(off) as *mut *mut u8) = v;
}
unsafe fn pairs(m: *const u8) -> (*mut u8, *mut u8) {
    (rd(m, 0), rd(m, 8))
}
unsafe fn pair_value(p: *mut u8) -> *mut J {
    p.add(PAIR_VALUE).cast()
}

/// `~pair()`: the value, then the key.
unsafe fn pair_destroy(p: *mut u8) {
    destroy_k::<LinearMap>(take(pair_value(p)));
    std_string_dispose(p);
}

/// Unwind cleanup for `json_copy`'s object branch: the key of a pair
/// whose value copy threw (the pair constructor's member cleanup), then the
/// vector's completed pairs in order and its buffer, then the `create`
/// block.
struct ObjCopyGuard {
    m: *mut u8,
    key: *mut u8,
}
impl Drop for ObjCopyGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.key.is_null() {
                std_string_dispose(self.key);
            }
            let (b, e) = pairs(self.m);
            let mut p = b;
            while p != e {
                pair_destroy(p);
                p = p.add(PAIR);
            }
            if !b.is_null() {
                let c: *mut u8 = rd(self.m, 16);
                operator_delete(b, c as usize - b as usize);
            }
            operator_delete(self.m, LINEAR_MAP_SIZE);
        }
    }
}
/// Unwind cleanup for `json_copy`'s array branch: the completed elements in
/// order, the buffer, then the `create` block.
struct ArrCopyGuard(*mut VecJ);
impl Drop for ArrCopyGuard {
    fn drop(&mut self) {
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
unsafe fn json_copy(src: J) -> J {
    match src.t {
        J_OBJECT => {
            let m = operator_new(LINEAR_MAP_SIZE);
            LinearMap::init(m);
            let mut g = ObjCopyGuard { m, key: null_mut() };
            let (b, e) = pairs(src.map());
            let n = (e as usize - b as usize) / PAIR;
            if n != 0 {
                let p = operator_new(n * PAIR);
                wr(m, 0, p);
                wr(m, 8, p);
                wr(m, 16, p.add(n * PAIR));
                let mut s = b;
                let mut d = p;
                while s != e {
                    std_string_from_bytes(d, s_bytes(s));
                    g.key = d;
                    *pair_value(d) = json_copy(*pair_value(s));
                    g.key = null_mut();
                    s = s.add(PAIR);
                    d = d.add(PAIR);
                    wr(m, 8, d);
                }
            }
            core::mem::forget(g);
            J { t: J_OBJECT, v: m as u64 }
        }
        J_ARRAY => {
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
        }
        J_STRING => {
            let s = operator_new(STRING_SIZE);
            let g = Block(s, STRING_SIZE);
            std_string_from_bytes(s, src.str_bytes());
            core::mem::forget(g);
            J { t: J_STRING, v: s as u64 }
        }
        _ => src,
    }
}

/// Unwind cleanup for a `LinearMap` reallocation (`_M_realloc_insert`):
/// the key of a pair whose value copy threw, the completed copies in order
/// (`uninitialized_copy`'s rollback), the new element, then the new block.
/// The map keeps its old buffer.
struct ReallocGuard {
    p: *mut u8,
    bytes: usize,
    slot: *mut u8,
    done: *mut u8,
    key: *mut u8,
}
impl Drop for ReallocGuard {
    fn drop(&mut self) {
        unsafe {
            if !self.key.is_null() {
                std_string_dispose(self.key);
            }
            let mut d = self.p;
            while d != self.done {
                pair_destroy(d);
                d = d.add(PAIR);
            }
            if !self.slot.is_null() {
                pair_destroy(self.slot);
            }
            operator_delete(self.p, self.bytes);
        }
    }
}

/// bson.cpp's `LinearMap`: a vector of pairs, appended to by `operator[]`.
pub(crate) struct LinearMap;

impl ObjKind for LinearMap {
    const SIZE: usize = LINEAR_MAP_SIZE;
    unsafe fn init(m: *mut u8) {
        core::ptr::write_bytes(m, 0, LINEAR_MAP_SIZE);
    }
    unsafe fn len(m: *mut u8) -> usize {
        let (b, e) = pairs(m);
        (e as usize - b as usize) / PAIR
    }
    /// `_elems.emplace_back(k, V()).second`. On reallocation the new pair is
    /// built first, then the old pairs are copied (not moved) in order and
    /// destroyed in order, then the old block is freed.
    unsafe fn index(m: *mut u8, k: &[u8]) -> *mut J {
        let (b, e) = pairs(m);
        let c = rd(m, 16);
        if e != c {
            std_string_from_bytes(e, k);
            *pair_value(e) = J::NULL;
            wr(m, 8, e.add(PAIR));
            return pair_value(e);
        }
        let n = (e as usize - b as usize) / PAIR;
        let new_cap = if n == 0 { 1 } else { 2 * n };
        let p = operator_new(new_cap * PAIR);
        let slot = p.add(n * PAIR);
        let mut g = ReallocGuard { p, bytes: new_cap * PAIR, slot: null_mut(), done: p, key: null_mut() };
        std_string_from_bytes(slot, k);
        *pair_value(slot) = J::NULL;
        g.slot = slot;
        let mut s = b;
        let mut d = p;
        while s != e {
            std_string_from_bytes(d, s_bytes(s));
            g.key = d;
            *pair_value(d) = json_copy(*pair_value(s));
            g.key = null_mut();
            s = s.add(PAIR);
            d = d.add(PAIR);
            g.done = d;
        }
        core::mem::forget(g);
        let mut s = b;
        while s != e {
            pair_destroy(s);
            s = s.add(PAIR);
        }
        if !b.is_null() {
            operator_delete(b, c as usize - b as usize);
        }
        wr(m, 0, p);
        wr(m, 8, p.add((n + 1) * PAIR));
        wr(m, 16, p.add(new_cap * PAIR));
        pair_value(slot)
    }
    unsafe fn take_values(m: *mut u8, stack: &mut VecJ) {
        let (b, e) = pairs(m);
        let mut p = b;
        while p != e {
            let v = take(pair_value(p));
            stack.emplace_back(|| v);
            p = p.add(PAIR);
        }
    }
    unsafe fn clear(m: *mut u8) {
        let (b, e) = pairs(m);
        let mut p = b;
        while p != e {
            pair_destroy(p);
            p = p.add(PAIR);
        }
        wr(m, 8, b);
    }
    unsafe fn drop_contents(m: *mut u8) {
        Self::clear(m);
        let b = rd(m, 0);
        if !b.is_null() {
            operator_delete(b, rd(m, 16) as usize - b as usize);
        }
    }
}

unsafe fn obj_pairs<'a>(j: *const J) -> impl Iterator<Item = (&'a [u8], *mut J)> {
    let (b, e) = pairs((*j).map());
    let n = (e as usize - b as usize) / PAIR;
    (0..n).map(move |i| {
        let p = b.add(i * PAIR);
        (s_bytes(p), pair_value(p))
    })
}

/// `basic_json::size()`
unsafe fn json_size(j: *const J) -> usize {
    match (*j).t {
        J_NULL => 0,
        J_OBJECT => LinearMap::len((*j).map()),
        J_ARRAY => (*(*j).arr()).len(),
        _ => 1,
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
unsafe fn throw_302(what: &[u8], j: *const J) -> ! {
    let mut msg = Temp::unbuilt();
    concat(msg.p(), &[what, type_name((*j).t)]);
    throw_type_error(302, msg.bytes())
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
    unsafe fn bytes<'a>(&mut self) -> &'a [u8] {
        s_bytes(self.p())
    }
}
impl Drop for LStr {
    fn drop(&mut self) {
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
        std_string_from_bytes($s.p(), b"");
        get_string_into(&mut $s, $j);
        let $s = &mut $s;
    };
}

unsafe fn get_string_into(s: &mut LStr, j: *const J) {
    if (*j).t != J_STRING {
        throw_302(b"type must be string, but is ", j);
    }
    s_copy_assign(s.p(), (*j).str_bytes());
}

/// An `std::optional<std::string>`, destroyed (if engaged) when dropped.
struct OptStr([u64; 4], bool);
impl OptStr {
    fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
    /// `opt = std::move(s)`
    unsafe fn assign_move(&mut self, s: *mut u8) {
        if self.1 {
            s_move_assign(self.p(), s);
        } else {
            s_move_construct(self.p(), s);
            self.1 = true;
        }
    }
}
impl Drop for OptStr {
    fn drop(&mut self) {
        if self.1 {
            unsafe { std_string_dispose(self.p()) }
        }
    }
}

/// An `std::vector<char>` (or an engaged `std::optional` of one), freed
/// when dropped.
struct VChar([*mut u8; 3]);
impl VChar {
    unsafe fn bytes<'a>(&self) -> &'a [u8] {
        let n = self.0[1] as usize - self.0[0] as usize;
        if n == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(self.0[0], n)
        }
    }
    unsafe fn free(&mut self) {
        if !self.0[0].is_null() {
            operator_delete(self.0[0], self.0[2] as usize - self.0[0] as usize);
        }
        self.0 = [core::ptr::null_mut(); 3];
    }
}
impl Drop for VChar {
    fn drop(&mut self) {
        unsafe { self.free() }
    }
}

/// libstdc++'s `__stoa` errno discipline around a `strto*` call: `errno` is
/// zeroed first and restored if the call left it zero.
unsafe fn stoa<T>(
    s: &mut LStr,
    name: &'static [u8],
    conv: impl FnOnce(*const c_char, *mut *mut c_char) -> T,
    out_of_range: impl FnOnce(&T) -> bool,
) -> T {
    let errno = __errno_location();
    let saved = *errno;
    *errno = 0;
    let p = s_ptr(s.p()) as *const c_char;
    let mut end: *mut c_char = core::ptr::null_mut();
    let v = conv(p, &mut end);
    if end as *const c_char == p {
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

// ---------------------------------------------------------------------------
// dom_elem_to_bson
// ---------------------------------------------------------------------------

/// A local `BsonArray` destroyed on unwind.
struct ArrLocal([u64; 3]);
impl Drop for ArrLocal {
    fn drop(&mut self) {
        unsafe { arr_destroy(self.0.as_mut_ptr().cast()) }
    }
}
/// A local `BsonDocument` destroyed when dropped.
struct DocLocal([u64; DOC_SIZE / 8]);
impl Drop for DocLocal {
    fn drop(&mut self) {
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
        unsafe { bson_destroy(self.0) }
    }
}

/// `dom_elem_to_bson(json)` into the uninitialized `out`.
unsafe fn dom_elem_to_bson(out: *mut u8, j: *const J) {
    match (*j).t {
        J_NULL => set_ty(out, T_NULL),
        J_STRING => {
            // Bson(json.get<std::string>()): the temporary is moved from.
            get_string!(s, j);
            set_ty(out, T_STRING);
            s_move_construct(val(out), s.p());
        }
        J_BOOLEAN => {
            set_ty(out, T_BOOL);
            *val(out) = (*j).v as u8;
        }
        J_INTEGER => {
            set_ty(out, T_INT64);
            *(val(out) as *mut i64) = (*j).v as i64;
        }
        J_UNSIGNED => {
            let v = (*j).v;
            if v <= i64::MAX as u64 {
                set_ty(out, T_INT64);
                *(val(out) as *mut i64) = v as i64;
            } else {
                set_ty(out, T_DOUBLE);
                *(val(out) as *mut f64) = v as f64;
            }
        }
        J_FLOAT => {
            set_ty(out, T_DOUBLE);
            *(val(out) as *mut u64) = (*j).v;
        }
        J_OBJECT => dom_obj_to_bson(out, j),
        J_ARRAY => {
            let mut arr = ArrLocal([0; 3]);
            let a = arr.0.as_mut_ptr().cast::<u8>();
            arr_init(a);
            let va = (*j).arr();
            let mut p = (*va).b;
            while p != (*va).e {
                let mut tmp = TmpSlot::zeroed();
                dom_elem_to_bson(tmp.p(), p);
                // Constructed: destroyed at the end of the full expression,
                // or on unwind if the insertion throws.
                let tmp = TmpGuard(tmp.p());
                arr_push_back_move(a, tmp.0);
                drop(tmp);
                p = p.add(1);
            }
            // Bson(BsonArray&&): the type, then `new BsonArray(std::move(out))`.
            set_ty(out, super::value::T_ARRAY);
            *(val(out) as *mut *mut u8) = crate::cxx::noexcept(|| super::value::arr_new_move(a));
        }
        // `binary` cannot come out of the parser.
        9 => terminate(b"should never see discarded\0", 633),
        _ => terminate(b"unknown json value type\0", 635),
    }
}

type FancyParser = unsafe fn(*mut u8, *const J);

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

/// `dom_obj_to_bson(json)` into the uninitialized `out`.
unsafe fn dom_obj_to_bson(out: *mut u8, j: *const J) {
    let n = LinearMap::len((*j).map());
    if n == 1 || n == 2 {
        let (key, value) = obj_pairs(j).next().unwrap();
        // `key[0]` of an empty key is the terminating NUL.
        if key.first() == Some(&b'$') {
            if let Some(f) = find_fancy(key) {
                // A one-member object passes its value, a two-member one
                // passes itself.
                f(out, if n == 1 { value } else { j });
                return;
            }
        }
    }
    let mut doc = DocLocal([0; DOC_SIZE / 8]);
    let d = doc.0.as_mut_ptr().cast::<u8>();
    doc_init(d);
    for (k, v) in obj_pairs(j) {
        // out[k] = dom_elem_to_bson(v): the right side first.
        let mut tmp = TmpSlot::zeroed();
        dom_elem_to_bson(tmp.p(), v);
        let tmp = TmpGuard(tmp.p());
        let slot = doc_index(d, k);
        bson_move_assign(slot, tmp.0);
        drop(tmp);
    }
    // `return out;`: Bson(BsonDocument&&), then the moved-from local dies.
    set_ty(out, T_DOCUMENT);
    *(val(out) as *mut *mut u8) = crate::cxx::noexcept(|| doc_new_move(d));
}

// ---------------------------------------------------------------------------
// The fancy parsers
// ---------------------------------------------------------------------------

unsafe fn parse_binary(out: *mut u8, j: *const J) {
    let mut base64 = VChar([core::ptr::null_mut(); 3]);
    let mut has_base64 = false;
    let mut sub_type: Option<u8> = None;
    if json_size(j) != 2 {
        throw_bson_error(b"invalid extended json $binary");
    }
    // Only an object's items can have these keys (an array's are indices,
    // a scalar's is empty).
    if (*j).t == J_OBJECT {
        for (k, v) in obj_pairs(j) {
            if k == b"base64" {
                get_string!(s, v);
                // base64.emplace(str.begin(), str.end())
                base64.free();
                let mut nv = [0u64; 3];
                vchar_from(nv.as_mut_ptr().cast(), s.bytes());
                base64.0 = core::mem::transmute::<[u64; 3], [*mut u8; 3]>(nv);
                has_base64 = true;
            } else if k == b"subType" {
                get_string!(s, v);
                let r = stoa(s, b"stoul\0", |p, e| strtoul(p, e, 16), |_| false);
                sub_type = Some(r as u8);
            }
        }
    }
    if !has_base64 || sub_type.is_none() {
        throw_bson_error(b"invalid extended json $binary");
    }
    let mut dec = [0u64; 4];
    let b = base64.bytes();
    base64_decode_to_vector(dec.as_mut_ptr().cast(), base64.0[0], b.len());
    let engaged = *(dec.as_ptr().cast::<u8>().add(24)) != 0;
    let decoded = VChar(core::mem::transmute::<[u64; 3], [*mut u8; 3]>([dec[0], dec[1], dec[2]]));
    if !engaged {
        core::mem::forget(decoded);
        throw_bson_error(b"Invalid base64 in $binary");
    }
    if sub_type == Some(0x04) {
        // std::copy_n(decoded->data(), 16, bytes.begin()): no size check.
        set_ty(out, T_UUID);
        for i in 0..16 {
            *val(out).add(i) = core::ptr::read_volatile(decoded.0[0].add(i));
        }
    } else {
        // There is no Bson(std::vector<char>&&): the vector is copied.
        set_ty(out, T_BINARY);
        // Bson(const std::vector<char>&) is noexcept.
        crate::cxx::noexcept(|| vchar_from(val(out), decoded.bytes()));
    }
    drop(decoded);
    drop(base64);
}

unsafe fn parse_date(out: *mut u8, j: *const J) {
    // dom_elem_to_bson(json).operator int64_t(): the (debug-only) type
    // assert is compiled out, so the union's first word is read regardless.
    let mut tmp = TmpSlot::zeroed();
    dom_elem_to_bson(tmp.p(), j);
    let tmp = TmpGuard(tmp.p());
    let millis = *(val(tmp.0) as *const i64);
    drop(tmp);
    set_ty(out, T_DATETIME);
    *(val(out) as *mut i64) = millis / 1000;
    // `(millis % 1000) * 1'000'000` is evaluated in 32 bits.
    *(val(out).add(8) as *mut i32) = ((millis % 1000) as i32).wrapping_mul(1_000_000);
    *val(out).add(12) = 0;
}

unsafe fn parse_max_key(out: *mut u8, _j: *const J) {
    set_ty(out, T_MAX_KEY);
}

unsafe fn parse_min_key(out: *mut u8, _j: *const J) {
    set_ty(out, T_MIN_KEY);
}

unsafe fn parse_number_decimal(out: *mut u8, j: *const J) {
    get_string!(s, j);
    let b = s.bytes();
    let mut d = [0u64; 2];
    decimal128_from_sd(d.as_mut_ptr().cast(), b.as_ptr(), b.len());
    set_ty(out, T_DECIMAL128);
    core::ptr::copy_nonoverlapping(d.as_ptr().cast::<u8>(), val(out), 16);
}

unsafe fn parse_number_double(out: *mut u8, j: *const J) {
    get_string!(s, j);
    let v = stoa(s, b"stod\0", |p, e| strtod(p, e), |_| false);
    set_ty(out, T_DOUBLE);
    *(val(out) as *mut f64) = v;
}

unsafe fn parse_number_int(out: *mut u8, j: *const J) {
    get_string!(s, j);
    let v = stoa(s, b"stoi\0", |p, e| strtol(p, e, 10), |v| *v < i32::MIN as i64 || *v > i32::MAX as i64);
    set_ty(out, T_INT32);
    *(val(out) as *mut i32) = v as i32;
}

unsafe fn parse_number_long(out: *mut u8, j: *const J) {
    get_string!(s, j);
    let v = stoa(s, b"stoll\0", |p, e| strtoll(p, e, 10), |_| false);
    set_ty(out, T_INT64);
    *(val(out) as *mut i64) = v;
}

unsafe fn parse_oid(out: *mut u8, j: *const J) {
    // ObjectId(json.get<std::string>().c_str()): StringData(const char*)
    // stops at the first NUL.
    get_string!(s, j);
    let p = s_ptr(s.p());
    let sd = StringDataV { data: p, size: strlen(p.cast()) };
    let mut oid = [0u8; 12];
    object_id_from_sd(oid.as_mut_ptr(), sd);
    set_ty(out, T_OBJECT_ID);
    core::ptr::copy_nonoverlapping(oid.as_ptr(), val(out), 12);
}

unsafe fn parse_regular_expression(out: *mut u8, j: *const J) {
    let mut pattern = OptStr([0; 4], false);
    let mut options = OptStr([0; 4], false);
    if json_size(j) != 2 {
        throw_bson_error(b"invalid extended json $binary");
    }
    if (*j).t == J_OBJECT {
        for (k, v) in obj_pairs(j) {
            if k == b"pattern" {
                get_string!(s, v);
                pattern.assign_move(s.p());
            } else if k == b"options" {
                get_string!(s, v);
                options.assign_move(s.p());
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
    s_move_construct(param.p(), pattern.p());
    let mut re = [0u64; 5];
    let rp = re.as_mut_ptr().cast::<u8>();
    regex_ctor(rp, param.p(), options.p());
    // Bson(const RegularExpression&): a copy.
    set_ty(out, T_REGEX);
    // Bson(const RegularExpression&) is noexcept.
    crate::cxx::noexcept(|| std_string_from_bytes(val(out), s_bytes(rp)));
    *(val(out).add(32) as *mut i32) = *(rp.add(32) as *const i32);
    std_string_dispose(rp);
    // Then the parameter, `options` and `pattern`, at the end of scope.
}

/// `v.get<uint32_t>()`: `from_json` for arithmetic types (booleans
/// included), with C++'s truncating conversions.
unsafe fn get_u32(j: *const J) -> u32 {
    match (*j).t {
        J_UNSIGNED | J_INTEGER => (*j).v as u32,
        J_FLOAT => {
            // cvttsd2si into a 64-bit register, then the low half.
            let d = f64::from_bits((*j).v);
            core::arch::x86_64::_mm_cvttsd_si64(core::arch::x86_64::_mm_set_sd(d)) as u32
        }
        J_BOOLEAN => (*j).v as u8 as u32,
        _ => throw_302(b"type must be number, but is ", j),
    }
}

unsafe fn parse_timestamp(out: *mut u8, j: *const J) {
    let mut t: Option<u32> = None;
    let mut i: Option<u32> = None;
    if json_size(j) != 2 {
        throw_bson_error(b"invalid extended json $timestamp");
    }
    if (*j).t == J_OBJECT {
        for (k, v) in obj_pairs(j) {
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
    set_ty(out, T_TIMESTAMP);
    *(val(out) as *mut u32) = t;
    *(val(out).add(4) as *mut u32) = i;
}

unsafe fn parse_uuid(out: *mut u8, j: *const J) {
    get_string!(s, j);
    let b = s.bytes();
    let mut u = [0u8; 16];
    uuid_from_sd(u.as_mut_ptr(), StringDataV { data: b.as_ptr(), size: b.len() });
    set_ty(out, T_UUID);
    core::ptr::copy_nonoverlapping(u.as_ptr(), val(out), 16);
}

// ---------------------------------------------------------------------------
// Exports
// ---------------------------------------------------------------------------

/// `Json::parse`'s local `result`, destroyed on the way out (or unwind).
struct Result(J);
impl Drop for Result {
    fn drop(&mut self) {
        // ~basic_json() is noexcept.
        unsafe { crate::cxx::noexcept(|| destroy_k::<LinearMap>(take(&mut self.0))) }
    }
}

unsafe fn span<'a>(p: *const u8, n: usize) -> &'a [u8] {
    if n == 0 {
        &[]
    } else {
        core::slice::from_raw_parts(p, n)
    }
}

/// `Bson parse(util::Span<const char> json)`:
/// `dom_elem_to_bson(Json::parse(json))`.
#[export_name = "_ZN5realm4bson5parseENS_4util4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C-unwind" fn bson_parse(out: *mut u8, p: *const u8, n: usize) -> *mut u8 {
    let mut result = Result(J::NULL);
    parse_k::<LinearMap>(span(p, n), &mut result.0, Mode::DomThrow);
    dom_elem_to_bson(out, &result.0);
    drop(result);
    out
}

/// `bool accept(util::Span<const char> json) noexcept`
#[export_name = "_ZN5realm4bson6acceptENS_4util4SpanIKcLm18446744073709551615EEE"]
pub unsafe extern "C" fn bson_accept(p: *const u8, n: usize) -> bool {
    json_accept(span(p, n))
}
