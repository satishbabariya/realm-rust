//! `realm::bson::Bson`, `BsonDocument` and `BsonArray` in their C++ layout,
//! with libstdc++'s allocation behaviour.
//!
//! A `Bson` is 48 bytes: the `Type` enum, then a 40-byte union (the largest
//! member is `RegularExpression`: a `std::string` and the option flags).
//! `BsonDocument` is an `IndexedMap<Bson>`: a
//! `std::unordered_map<std::string, Bson>` (56 bytes) followed by the
//! insertion-ordered `std::vector<std::string>` of keys. `BsonArray` is a
//! `std::vector<Bson>`. Documents and arrays are held through a
//! `unique_ptr`, so every nested container is its own `operator new` block.
//!
//! The hash table is libstdc++'s `_Hashtable` (cached `std::hash<string>`
//! codes, `_Prime_rehash_policy`, the single inline bucket of an empty
//! table): copying a document allocates its nodes in list order, and the
//! list order follows libstdc++'s bucket-begin insertion, so it is mirrored
//! node for node.

use crate::cxx::{operator_delete, operator_new};
use crate::serializer::{s_bytes, s_move_construct};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use core::ptr::null_mut;

// `Bson::Type`
pub(crate) const T_NULL: u32 = 0;
pub(crate) const T_INT32: u32 = 1;
pub(crate) const T_INT64: u32 = 2;
pub(crate) const T_BOOL: u32 = 3;
pub(crate) const T_DOUBLE: u32 = 4;
pub(crate) const T_STRING: u32 = 5;
pub(crate) const T_BINARY: u32 = 6;
pub(crate) const T_TIMESTAMP: u32 = 7;
pub(crate) const T_DATETIME: u32 = 8;
pub(crate) const T_OBJECT_ID: u32 = 9;
pub(crate) const T_DECIMAL128: u32 = 10;
pub(crate) const T_REGEX: u32 = 11;
pub(crate) const T_MAX_KEY: u32 = 12;
pub(crate) const T_MIN_KEY: u32 = 13;
pub(crate) const T_DOCUMENT: u32 = 14;
pub(crate) const T_ARRAY: u32 = 15;
pub(crate) const T_UUID: u32 = 16;

pub(crate) const BSON_SIZE: usize = 48;
/// The union.
pub(crate) const B_VAL: usize = 8;
/// `RegularExpression::m_options`, after `m_pattern`.
const REGEX_OPTIONS: usize = 32;
const STRING_SIZE: usize = 32;
const VEC_SIZE: usize = 24;

// _Hashtable<std::string, pair<const string, Bson>, ...>
const H_BUCKETS: usize = 0;
const H_BUCKET_COUNT: usize = 8;
const H_BEFORE_BEGIN: usize = 16;
const H_ELEMENT_COUNT: usize = 24;
const H_POLICY: usize = 32;
const H_NEXT_RESIZE: usize = 40;
const H_SINGLE_BUCKET: usize = 48;
// node: next, key, value, cached hash code
const N_KEY: usize = 8;
const N_VAL: usize = 40;
const N_HASH: usize = 88;
const NODE_SIZE: usize = 96;
// IndexedMap: m_map, then m_keys
const DOC_KEYS: usize = 56;
pub(crate) const DOC_SIZE: usize = 80;

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZSt11_Hash_bytesPKvmm"]
    fn hash_bytes(p: *const u8, len: usize, seed: usize) -> usize;
    #[link_name = "_ZNKSt8__detail20_Prime_rehash_policy14_M_need_rehashEmmm"]
    fn need_rehash(policy: *const u8, n_bkt: usize, n_elt: usize, n_ins: usize) -> NeedRehash;
    fn memcmp(a: *const core::ffi::c_void, b: *const core::ffi::c_void, n: usize) -> i32;
}
#[allow(clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZNK5realm10Decimal128eqERKS0_"]
    fn decimal128_eq(a: *const u8, b: *const u8) -> bool;
    #[link_name = "_ZNK5realm4bson17RegularExpression7patternB5cxx11Ev"]
    fn regex_pattern(ret: *mut u8, re: *const u8) -> *mut u8;
    #[link_name = "_ZNK5realm4bson17RegularExpression7optionsEv"]
    fn regex_options(re: *const u8) -> i32;
}

/// `std::pair<bool, std::size_t>`, returned in registers.
#[repr(C)]
struct NeedRehash {
    rehash: bool,
    n: usize,
}

#[inline]
pub(crate) unsafe fn ty(b: *const u8) -> u32 {
    *b.cast::<u32>()
}
#[inline]
pub(crate) unsafe fn set_ty(b: *mut u8, t: u32) {
    *b.cast::<u32>() = t;
}
#[inline]
pub(crate) unsafe fn val(b: *const u8) -> *mut u8 {
    b.add(B_VAL) as *mut u8
}
#[inline]
unsafe fn rd<T: Copy>(p: *const u8, off: usize) -> T {
    p.add(off).cast::<T>().read()
}
#[inline]
unsafe fn wr<T>(p: *mut u8, off: usize, v: T) {
    p.add(off).cast::<T>().write(v)
}

/// An `operator new` block that is freed if construction unwinds.
pub(crate) struct Block(pub(crate) *mut u8, pub(crate) usize);
impl Drop for Block {
    fn drop(&mut self) {
        unsafe { operator_delete(self.0, self.1) }
    }
}

/// `std::hash<std::string>`
pub(crate) unsafe fn hash_string(k: &[u8]) -> usize {
    hash_bytes(k.as_ptr(), k.len(), 0xc70f6907)
}

// ---------------------------------------------------------------------------
// std::vector<char>, std::vector<std::string>, std::vector<Bson>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn v_b(v: *const u8) -> *mut u8 {
    rd(v, 0)
}
#[inline]
unsafe fn v_e(v: *const u8) -> *mut u8 {
    rd(v, 8)
}
#[inline]
unsafe fn v_c(v: *const u8) -> *mut u8 {
    rd(v, 16)
}
pub(crate) unsafe fn v_init(v: *mut u8) {
    core::ptr::write_bytes(v, 0, VEC_SIZE);
}
pub(crate) unsafe fn v_bytes<'a>(v: *const u8) -> &'a [u8] {
    let b = v_b(v);
    if b.is_null() {
        return &[];
    }
    core::slice::from_raw_parts(b, v_e(v) as usize - b as usize)
}
/// `_M_deallocate(begin, cap)`
unsafe fn v_free(v: *const u8) {
    let b = v_b(v);
    if !b.is_null() {
        operator_delete(b, v_c(v) as usize - b as usize);
    }
}
/// The move constructor.
unsafe fn v_move(dst: *mut u8, src: *mut u8) {
    core::ptr::copy_nonoverlapping(src, dst, VEC_SIZE);
    v_init(src);
}

/// `std::vector<char>(first, last)` / the copy constructor: exactly `n`
/// bytes (none when empty).
pub(crate) unsafe fn vchar_from(v: *mut u8, bytes: &[u8]) {
    v_init(v);
    if bytes.is_empty() {
        return;
    }
    let p = operator_new(bytes.len());
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    wr(v, 0, p);
    wr(v, 8, p.add(bytes.len()));
    wr(v, 16, p.add(bytes.len()));
}
pub(crate) unsafe fn vchar_destroy(v: *mut u8) {
    v_free(v);
}

/// `std::vector<std::string>` copy constructor.
unsafe fn vstring_copy(dst: *mut u8, src: *const u8) {
    v_init(dst);
    let n = (v_e(src) as usize - v_b(src) as usize) / STRING_SIZE;
    if n == 0 {
        return;
    }
    let p = operator_new(n * STRING_SIZE);
    wr(dst, 0, p);
    wr(dst, 8, p);
    wr(dst, 16, p.add(n * STRING_SIZE));
    // An unwind destroys the strings built so far and frees the buffer
    // (the vector's destructor does the same).
    let guard = VStringGuard(dst);
    for i in 0..n {
        std_string_from_bytes(p.add(i * STRING_SIZE), s_bytes(v_b(src).add(i * STRING_SIZE)));
        wr(dst, 8, p.add((i + 1) * STRING_SIZE));
    }
    core::mem::forget(guard);
}
struct VStringGuard(*mut u8);
impl Drop for VStringGuard {
    fn drop(&mut self) {
        unsafe { vstring_destroy(self.0) }
    }
}
unsafe fn vstring_destroy(v: *mut u8) {
    let mut p = v_b(v);
    while p != v_e(v) {
        std_string_dispose(p);
        p = p.add(STRING_SIZE);
    }
    v_free(v);
}
/// `push_back(const std::string&)`: the copy is built in the new buffer
/// before the old strings are moved over.
unsafe fn vstring_push_back(v: *mut u8, k: &[u8]) {
    if v_e(v) != v_c(v) {
        std_string_from_bytes(v_e(v), k);
        wr(v, 8, v_e(v).add(STRING_SIZE));
        return;
    }
    let len = (v_e(v) as usize - v_b(v) as usize) / STRING_SIZE;
    let n = len + len.max(1);
    let p = operator_new(n * STRING_SIZE);
    let guard = Block(p, n * STRING_SIZE);
    std_string_from_bytes(p.add(len * STRING_SIZE), k);
    core::mem::forget(guard);
    for i in 0..len {
        s_move_construct(p.add(i * STRING_SIZE), v_b(v).add(i * STRING_SIZE));
        std_string_dispose(v_b(v).add(i * STRING_SIZE));
    }
    v_free(v);
    wr(v, 0, p);
    wr(v, 8, p.add((len + 1) * STRING_SIZE));
    wr(v, 16, p.add(n * STRING_SIZE));
}

/// `BsonArray` (`std::vector<Bson>`) length.
pub(crate) unsafe fn arr_len(a: *const u8) -> usize {
    (v_e(a) as usize - v_b(a) as usize) / BSON_SIZE
}
pub(crate) unsafe fn arr_at(a: *const u8, i: usize) -> *mut u8 {
    v_b(a).add(i * BSON_SIZE)
}
pub(crate) unsafe fn arr_init(a: *mut u8) {
    v_init(a);
}
/// `~vector<Bson>()`
pub(crate) unsafe fn arr_destroy(a: *mut u8) {
    let mut p = v_b(a);
    while p != v_e(a) {
        bson_destroy(p);
        p = p.add(BSON_SIZE);
    }
    v_free(a);
}
/// The copy constructor (`Bson(const Bson&)` per element).
unsafe fn arr_copy(dst: *mut u8, src: *const u8) {
    v_init(dst);
    let n = arr_len(src);
    if n == 0 {
        return;
    }
    let p = operator_new(n * BSON_SIZE);
    wr(dst, 0, p);
    wr(dst, 8, p);
    wr(dst, 16, p.add(n * BSON_SIZE));
    let guard = ArrGuard(dst);
    for i in 0..n {
        bson_copy_construct(p.add(i * BSON_SIZE), arr_at(src, i));
        wr(dst, 8, p.add((i + 1) * BSON_SIZE));
    }
    core::mem::forget(guard);
}
struct ArrGuard(*mut u8);
impl Drop for ArrGuard {
    fn drop(&mut self) {
        unsafe { arr_destroy(self.0) }
    }
}
/// `push_back(Bson&&)`: `_M_realloc_insert` grows to `size + max(size, 1)`,
/// move-constructs the new element, then relocates the old ones.
pub(crate) unsafe fn arr_push_back_move(a: *mut u8, b: *mut u8) {
    if v_e(a) != v_c(a) {
        bson_move_construct(v_e(a), b);
        wr(a, 8, v_e(a).add(BSON_SIZE));
        return;
    }
    let len = arr_len(a);
    let n = len + len.max(1);
    let p = operator_new(n * BSON_SIZE);
    bson_move_construct(p.add(len * BSON_SIZE), b);
    for i in 0..len {
        bson_move_construct(p.add(i * BSON_SIZE), arr_at(a, i));
        bson_destroy(arr_at(a, i));
    }
    v_free(a);
    wr(a, 0, p);
    wr(a, 8, p.add((len + 1) * BSON_SIZE));
    wr(a, 16, p.add(n * BSON_SIZE));
}
/// `new BsonArray(std::move(v))`
pub(crate) unsafe fn arr_new_move(src: *mut u8) -> *mut u8 {
    let p = operator_new(VEC_SIZE);
    v_move(p, src);
    p
}
/// `std::unique_ptr<BsonArray>::reset()`
unsafe fn arr_delete(p: *mut u8) {
    if !p.is_null() {
        arr_destroy(p);
        operator_delete(p, VEC_SIZE);
    }
}

// ---------------------------------------------------------------------------
// _Hashtable<std::string, std::pair<const std::string, Bson>>
// ---------------------------------------------------------------------------

#[inline]
unsafe fn h_bucket_count(h: *const u8) -> usize {
    rd(h, H_BUCKET_COUNT)
}
#[inline]
unsafe fn h_buckets(h: *const u8) -> *mut *mut u8 {
    rd(h, H_BUCKETS)
}
#[inline]
unsafe fn h_begin(h: *const u8) -> *mut u8 {
    rd(h, H_BEFORE_BEGIN)
}
#[inline]
unsafe fn h_before_begin(h: *mut u8) -> *mut u8 {
    h.add(H_BEFORE_BEGIN)
}
#[inline]
unsafe fn n_next(n: *const u8) -> *mut u8 {
    rd(n, 0)
}
#[inline]
pub(crate) unsafe fn n_key<'a>(n: *const u8) -> &'a [u8] {
    s_bytes(n.add(N_KEY))
}
#[inline]
pub(crate) unsafe fn n_val(n: *const u8) -> *mut u8 {
    n.add(N_VAL) as *mut u8
}
#[inline]
unsafe fn n_hash(n: *const u8) -> usize {
    rd(n, N_HASH)
}
#[inline]
unsafe fn h_len(h: *const u8) -> usize {
    rd(h, H_ELEMENT_COUNT)
}

/// The default constructor.
unsafe fn h_init(h: *mut u8) {
    wr(h, H_BUCKETS, h.add(H_SINGLE_BUCKET));
    wr(h, H_BUCKET_COUNT, 1usize);
    wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
    wr(h, H_ELEMENT_COUNT, 0usize);
    wr(h, H_POLICY, 1.0f32);
    wr(h, H_POLICY + 4, 0u32);
    wr(h, H_NEXT_RESIZE, 0usize);
    wr(h, H_SINGLE_BUCKET, null_mut::<u8>());
}

/// `_M_allocate_buckets(n)`: the inline single bucket, or `n` zeroed slots.
unsafe fn h_allocate_buckets(h: *mut u8, n: usize) -> *mut *mut u8 {
    if n == 1 {
        wr(h, H_SINGLE_BUCKET, null_mut::<u8>());
        return h.add(H_SINGLE_BUCKET).cast();
    }
    let p = operator_new(n * 8);
    core::ptr::write_bytes(p, 0, n * 8);
    p.cast()
}
unsafe fn h_deallocate_buckets(h: *mut u8, b: *mut *mut u8, n: usize) {
    if b as *mut u8 != h.add(H_SINGLE_BUCKET) {
        operator_delete(b.cast(), n * 8);
    }
}

/// `~_Hashtable()`: `clear()` (each node: the `Bson`, then the key, then
/// the node), then the bucket array.
unsafe fn h_destroy(h: *mut u8) {
    let mut n = h_begin(h);
    while !n.is_null() {
        let next = n_next(n);
        bson_destroy(n_val(n));
        std_string_dispose(n.add(N_KEY));
        operator_delete(n, NODE_SIZE);
        n = next;
    }
    core::ptr::write_bytes(h_buckets(h).cast::<u8>(), 0, h_bucket_count(h) * 8);
    wr(h, H_ELEMENT_COUNT, 0usize);
    wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
    h_deallocate_buckets(h, h_buckets(h), h_bucket_count(h));
}

/// `__small_size_threshold()` for `std::hash<std::string>` (not a fast hash).
const H_SMALL_SIZE: usize = 20;

/// The node of `k`, or null (`find`): a linear scan up to the small-size
/// threshold, then the bucket of the cached hash. Keys are unique, so both
/// find the same node; neither allocates.
pub(crate) unsafe fn h_find(h: *const u8, k: &[u8]) -> *mut u8 {
    if h_len(h) <= H_SMALL_SIZE {
        let mut n = h_begin(h);
        while !n.is_null() {
            if n_key(n) == k {
                return n;
            }
            n = n_next(n);
        }
        return null_mut();
    }
    let code = hash_string(k);
    let count = h_bucket_count(h);
    let bkt = code % count;
    let prev = *h_buckets(h).add(bkt);
    if prev.is_null() {
        return null_mut();
    }
    let mut n = n_next(prev);
    loop {
        if n_hash(n) == code && n_key(n) == k {
            return n;
        }
        let next = n_next(n);
        if next.is_null() || n_hash(next) % count != bkt {
            return null_mut();
        }
        n = next;
    }
}

/// `_M_rehash_aux(n, true_type)`
unsafe fn h_rehash(h: *mut u8, bkt_count: usize) {
    let new_buckets = h_allocate_buckets(h, bkt_count);
    let mut p = h_begin(h);
    let bb = h_before_begin(h);
    wr(h, H_BEFORE_BEGIN, null_mut::<u8>());
    let mut bbegin_bkt = 0usize;
    while !p.is_null() {
        let next = n_next(p);
        let bkt = n_hash(p) % bkt_count;
        if (*new_buckets.add(bkt)).is_null() {
            wr(p, 0, h_begin(h));
            wr(h, H_BEFORE_BEGIN, p);
            *new_buckets.add(bkt) = bb;
            if !n_next(p).is_null() {
                *new_buckets.add(bbegin_bkt) = p;
            }
            bbegin_bkt = bkt;
        } else {
            let prev = *new_buckets.add(bkt);
            wr(p, 0, n_next(prev));
            wr(prev, 0, p);
        }
        p = next;
    }
    h_deallocate_buckets(h, h_buckets(h), h_bucket_count(h));
    wr(h, H_BUCKET_COUNT, bkt_count);
    wr(h, H_BUCKETS, new_buckets);
}

/// `_M_insert_unique_node(bkt, code, node)`
unsafe fn h_insert_unique_node(h: *mut u8, code: usize, node: *mut u8) {
    let saved = rd::<usize>(h, H_NEXT_RESIZE);
    let r = need_rehash(h.add(H_POLICY), h_bucket_count(h), h_len(h), 1);
    if r.rehash {
        let guard = RehashGuard(h, saved);
        h_rehash(h, r.n);
        core::mem::forget(guard);
    }
    wr(node, N_HASH, code);
    let bkt = code % h_bucket_count(h);
    let buckets = h_buckets(h);
    let slot = *buckets.add(bkt);
    if !slot.is_null() {
        wr(node, 0, n_next(slot));
        wr(slot, 0, node);
    } else {
        wr(node, 0, h_begin(h));
        wr(h, H_BEFORE_BEGIN, node);
        if !n_next(node).is_null() {
            *buckets.add(n_hash(n_next(node)) % h_bucket_count(h)) = node;
        }
        *buckets.add(bkt) = h_before_begin(h);
    }
    wr(h, H_ELEMENT_COUNT, h_len(h) + 1);
}
/// `_M_rehash`'s catch: restore the policy state.
struct RehashGuard(*mut u8, usize);
impl Drop for RehashGuard {
    fn drop(&mut self) {
        unsafe { wr(self.0, H_NEXT_RESIZE, self.1) }
    }
}

/// `unordered_map::operator[](const key_type&)` for an absent key: the node
/// (96 bytes, then the key's copy, then `Bson()`) is built before the
/// rehash check.
unsafe fn h_insert_default(h: *mut u8, k: &[u8]) -> *mut u8 {
    let code = hash_string(k);
    let n = operator_new(NODE_SIZE);
    let guard = Block(n, NODE_SIZE);
    std_string_from_bytes(n.add(N_KEY), k);
    core::mem::forget(guard);
    set_ty(n_val(n), T_NULL);
    let guard = NodeGuard(n);
    h_insert_unique_node(h, code, n);
    core::mem::forget(guard);
    n
}
/// `_Scoped_node`: an unlinked node destroyed and freed on unwind.
struct NodeGuard(*mut u8);
impl Drop for NodeGuard {
    fn drop(&mut self) {
        unsafe {
            bson_destroy(n_val(self.0));
            std_string_dispose(self.0.add(N_KEY));
            operator_delete(self.0, NODE_SIZE);
        }
    }
}

/// The copy constructor (`_M_assign`): buckets first, then the nodes in
/// list order, each with the source's cached hash code.
unsafe fn h_copy(dst: *mut u8, src: *const u8) {
    wr(dst, H_BUCKETS, null_mut::<u8>());
    wr(dst, H_BUCKET_COUNT, h_bucket_count(src));
    wr(dst, H_BEFORE_BEGIN, null_mut::<u8>());
    wr(dst, H_ELEMENT_COUNT, h_len(src));
    core::ptr::copy_nonoverlapping(src.add(H_POLICY), dst.add(H_POLICY), 16);
    wr(dst, H_SINGLE_BUCKET, null_mut::<u8>());
    let buckets = h_allocate_buckets(dst, h_bucket_count(src));
    wr(dst, H_BUCKETS, buckets);
    let guard = HCopyGuard(dst);
    let mut s = h_begin(src);
    let mut prev: *mut u8 = null_mut();
    while !s.is_null() {
        let n = operator_new(NODE_SIZE);
        let nguard = Block(n, NODE_SIZE);
        std_string_from_bytes(n.add(N_KEY), n_key(s));
        {
            let kguard = StrGuard(n.add(N_KEY));
            bson_copy_construct(n_val(n), n_val(s));
            core::mem::forget(kguard);
        }
        core::mem::forget(nguard);
        wr(n, 0, null_mut::<u8>());
        wr(n, N_HASH, n_hash(s));
        let bkt = n_hash(n) % h_bucket_count(dst);
        if prev.is_null() {
            wr(dst, H_BEFORE_BEGIN, n);
            *buckets.add(bkt) = h_before_begin(dst);
        } else {
            wr(prev, 0, n);
            if (*buckets.add(bkt)).is_null() {
                *buckets.add(bkt) = prev;
            }
        }
        prev = n;
        s = n_next(s);
    }
    core::mem::forget(guard);
}
/// `_M_assign`'s catch: `clear()` and free the buckets.
struct HCopyGuard(*mut u8);
impl Drop for HCopyGuard {
    fn drop(&mut self) {
        unsafe { h_destroy(self.0) }
    }
}
struct StrGuard(*mut u8);
impl Drop for StrGuard {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0) }
    }
}

/// The move constructor: the single bucket cannot move, and the bucket
/// pointing at `_M_before_begin` must be redirected.
unsafe fn h_move(dst: *mut u8, src: *mut u8) {
    core::ptr::copy_nonoverlapping(src, dst, 56);
    if h_buckets(src) as *mut u8 == src.add(H_SINGLE_BUCKET) {
        wr(dst, H_BUCKETS, dst.add(H_SINGLE_BUCKET));
    }
    let b = h_begin(dst);
    if !b.is_null() {
        *h_buckets(dst).add(n_hash(b) % h_bucket_count(dst)) = h_before_begin(dst);
    }
    // _M_reset()
    wr(src, H_NEXT_RESIZE, 0usize);
    wr(src, H_BUCKET_COUNT, 1usize);
    wr(src, H_SINGLE_BUCKET, null_mut::<u8>());
    wr(src, H_BUCKETS, src.add(H_SINGLE_BUCKET));
    wr(src, H_BEFORE_BEGIN, null_mut::<u8>());
    wr(src, H_ELEMENT_COUNT, 0usize);
}

/// `_Equality::_M_equal`: every node of `a` has an equal node (key, then
/// value) in `b`, visited in `a`'s list order.
unsafe fn h_equal(a: *const u8, b: *const u8) -> bool {
    if h_len(a) != h_len(b) {
        return false;
    }
    let mut x = h_begin(a);
    while !x.is_null() {
        let y = h_find(b, n_key(x));
        if y.is_null() || !bson_eq(n_val(y), n_val(x)) {
            return false;
        }
        x = n_next(x);
    }
    true
}

// ---------------------------------------------------------------------------
// BsonDocument (IndexedMap<Bson>)
// ---------------------------------------------------------------------------

pub(crate) unsafe fn doc_init(d: *mut u8) {
    h_init(d);
    v_init(d.add(DOC_KEYS));
}
/// `~IndexedMap()`: the keys, then the map.
pub(crate) unsafe fn doc_destroy(d: *mut u8) {
    vstring_destroy(d.add(DOC_KEYS));
    h_destroy(d);
}
pub(crate) unsafe fn doc_len(d: *const u8) -> usize {
    h_len(d)
}
/// `m_keys[i]`
pub(crate) unsafe fn doc_key<'a>(d: *const u8, i: usize) -> &'a [u8] {
    s_bytes(v_b(d.add(DOC_KEYS)).add(i * STRING_SIZE))
}
/// `m_map.at(k)`: the keys vector and the map always agree.
pub(crate) unsafe fn doc_at(d: *const u8, k: &[u8]) -> *mut u8 {
    n_val(h_find(d, k))
}
/// `IndexedMap::operator[](k)`: an existing value, or the key appended to
/// `m_keys` and then a new node.
pub(crate) unsafe fn doc_index(d: *mut u8, k: &[u8]) -> *mut u8 {
    let n = h_find(d, k);
    if !n.is_null() {
        return n_val(n);
    }
    vstring_push_back(d.add(DOC_KEYS), k);
    n_val(h_insert_default(d, k))
}
/// `BsonDocument(const BsonDocument&)`
unsafe fn doc_copy(dst: *mut u8, src: *const u8) {
    h_copy(dst, src);
    let guard = HCopyGuard(dst);
    vstring_copy(dst.add(DOC_KEYS), src.add(DOC_KEYS));
    core::mem::forget(guard);
}
/// `BsonDocument(BsonDocument&&)`
pub(crate) unsafe fn doc_move(dst: *mut u8, src: *mut u8) {
    h_move(dst, src);
    v_move(dst.add(DOC_KEYS), src.add(DOC_KEYS));
}
/// `new BsonDocument(std::move(d))`
pub(crate) unsafe fn doc_new_move(src: *mut u8) -> *mut u8 {
    let p = operator_new(DOC_SIZE);
    doc_move(p, src);
    p
}
/// `std::unique_ptr<BsonDocument>::reset()`
unsafe fn doc_delete(p: *mut u8) {
    if !p.is_null() {
        doc_destroy(p);
        operator_delete(p, DOC_SIZE);
    }
}
/// `BsonDocument::operator==`: the maps only (not the key order).
unsafe fn doc_eq(a: *const u8, b: *const u8) -> bool {
    h_equal(a, b)
}

/// A stack `BsonDocument`/`BsonArray` copy of a document's or array's
/// value (`static_cast<BsonDocument>(b)`), destroyed in place.
pub(crate) struct DocCopy(pub(crate) [u64; DOC_SIZE / 8]);
impl DocCopy {
    pub(crate) unsafe fn of(&mut self, src: *const u8) {
        doc_copy(self.0.as_mut_ptr().cast(), src);
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
pub(crate) struct ArrCopy(pub(crate) [u64; 3]);
impl ArrCopy {
    pub(crate) unsafe fn of(&mut self, src: *const u8) {
        arr_copy(self.0.as_mut_ptr().cast(), src);
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}

// ---------------------------------------------------------------------------
// Bson
// ---------------------------------------------------------------------------

/// Bytes of the trivially copied members.
fn scalar_size(t: u32) -> usize {
    match t {
        T_INT32 => 4,
        T_INT64 | T_DOUBLE | T_TIMESTAMP => 8,
        T_BOOL => 1,
        T_DATETIME | T_DECIMAL128 | T_UUID => 16,
        T_OBJECT_ID => 12,
        _ => 0,
    }
}

/// `Bson::~Bson()`
#[export_name = "_ZN5realm4bson4BsonD2Ev"]
pub unsafe extern "C" fn bson_destroy(b: *mut u8) {
    let v = val(b);
    match ty(b) {
        T_STRING => std_string_dispose(v),
        T_BINARY => vchar_destroy(v),
        T_REGEX => std_string_dispose(v),
        T_DOCUMENT => {
            let p: *mut u8 = rd(v, 0);
            wr(v, 0, null_mut::<u8>());
            doc_delete(p);
        }
        T_ARRAY => {
            let p: *mut u8 = rd(v, 0);
            wr(v, 0, null_mut::<u8>());
            arr_delete(p);
        }
        _ => {}
    }
}
#[export_name = "_ZN5realm4bson4BsonD1Ev"]
pub unsafe extern "C" fn bson_d1(b: *mut u8) {
    bson_destroy(b)
}

/// `Bson& Bson::operator=(Bson&&)`
#[export_name = "_ZN5realm4bson4BsonaSEOS1_"]
pub unsafe extern "C" fn bson_move_assign(this: *mut u8, v: *mut u8) -> *mut u8 {
    if this == v {
        return this;
    }
    bson_destroy(this);
    let t = ty(v);
    set_ty(this, t);
    let (d, s) = (val(this), val(v));
    match t {
        T_BINARY => v_move(d, s),
        T_REGEX => {
            s_move_construct(d, s);
            wr(d, REGEX_OPTIONS, rd::<i32>(s, REGEX_OPTIONS));
        }
        T_STRING => s_move_construct(d, s),
        T_DOCUMENT | T_ARRAY => {
            wr(d, 0, rd::<*mut u8>(s, 0));
            wr(s, 0, null_mut::<u8>());
        }
        _ => core::ptr::copy_nonoverlapping(s, d, scalar_size(t)),
    }
    this
}

/// `Bson& Bson::operator=(const Bson&)`
#[export_name = "_ZN5realm4bson4BsonaSERKS1_"]
pub unsafe extern "C-unwind" fn bson_copy_assign(this: *mut u8, v: *const u8) -> *mut u8 {
    if this as *const u8 == v {
        return this;
    }
    bson_destroy(this);
    let t = ty(v);
    set_ty(this, t);
    let (d, s) = (val(this), val(v));
    match t {
        T_BINARY => vchar_from(d, v_bytes(s)),
        T_REGEX => {
            std_string_from_bytes(d, s_bytes(s));
            wr(d, REGEX_OPTIONS, rd::<i32>(s, REGEX_OPTIONS));
        }
        T_STRING => std_string_from_bytes(d, s_bytes(s)),
        T_DOCUMENT => {
            let p = operator_new(DOC_SIZE);
            let guard = Block(p, DOC_SIZE);
            doc_copy(p, rd(s, 0));
            core::mem::forget(guard);
            wr(d, 0, p);
        }
        T_ARRAY => {
            let p = operator_new(VEC_SIZE);
            let guard = Block(p, VEC_SIZE);
            arr_copy(p, rd(s, 0));
            core::mem::forget(guard);
            wr(d, 0, p);
        }
        _ => core::ptr::copy_nonoverlapping(s, d, scalar_size(t)),
    }
    this
}

/// `Bson::Bson(const Bson&)`: null, then the copy assignment.
#[export_name = "_ZN5realm4bson4BsonC2ERKS1_"]
pub unsafe extern "C-unwind" fn bson_copy_construct(this: *mut u8, v: *const u8) {
    set_ty(this, T_NULL);
    bson_copy_assign(this, v);
}
#[export_name = "_ZN5realm4bson4BsonC1ERKS1_"]
pub unsafe extern "C-unwind" fn bson_copy_c1(this: *mut u8, v: *const u8) {
    bson_copy_construct(this, v)
}
/// `Bson::Bson(Bson&&)`
#[export_name = "_ZN5realm4bson4BsonC2EOS1_"]
pub unsafe extern "C" fn bson_move_construct(this: *mut u8, v: *mut u8) {
    set_ty(this, T_NULL);
    bson_move_assign(this, v);
}
#[export_name = "_ZN5realm4bson4BsonC1EOS1_"]
pub unsafe extern "C" fn bson_move_c1(this: *mut u8, v: *mut u8) {
    bson_move_construct(this, v)
}

/// `Bson::Type Bson::type() const`
#[export_name = "_ZNK5realm4bson4Bson4typeEv"]
pub unsafe extern "C" fn bson_type(this: *const u8) -> u32 {
    ty(this)
}

/// `std::string RegularExpression::pattern() const` into `out`, disposed on
/// drop.
struct Pattern([u64; 4]);
impl Pattern {
    unsafe fn of(&mut self, re: *const u8) {
        regex_pattern(self.0.as_mut_ptr().cast(), re);
    }
    unsafe fn bytes<'a>(&self) -> &'a [u8] {
        s_bytes(self.0.as_ptr().cast())
    }
}
impl Drop for Pattern {
    fn drop(&mut self) {
        unsafe { std_string_dispose(self.0.as_mut_ptr().cast()) }
    }
}

/// `operator==(const RegularExpression&, const RegularExpression&)`: the
/// right pattern copy is made first, and the left one destroyed first.
unsafe fn regex_eq(a: *const u8, b: *const u8) -> bool {
    let mut rp = core::mem::MaybeUninit::<Pattern>::uninit();
    (*rp.as_mut_ptr()).of(b);
    let rp = rp.assume_init_mut();
    let mut lp = core::mem::MaybeUninit::<Pattern>::uninit();
    (*lp.as_mut_ptr()).of(a);
    let lp = lp.assume_init_mut();
    let eq = lp.bytes() == rp.bytes() && regex_options(a) == regex_options(b);
    core::ptr::drop_in_place(lp);
    core::ptr::drop_in_place(rp);
    eq
}

/// `bool Bson::operator==(const Bson&) const`
#[export_name = "_ZNK5realm4bson4BsoneqERKS1_"]
pub unsafe extern "C-unwind" fn bson_eq(this: *const u8, other: *const u8) -> bool {
    let t = ty(this);
    if t != ty(other) {
        return false;
    }
    let (a, b) = (val(this), val(other));
    match t {
        T_NULL => true,
        T_INT32 => rd::<i32>(a, 0) == rd::<i32>(b, 0),
        T_INT64 => rd::<i64>(a, 0) == rd::<i64>(b, 0),
        T_BOOL => rd::<u8>(a, 0) == rd::<u8>(b, 0),
        T_DOUBLE => rd::<f64>(a, 0) == rd::<f64>(b, 0),
        T_DATETIME => timestamp_eq(a, b),
        T_TIMESTAMP => rd::<u32>(a, 0) == rd::<u32>(b, 0) && rd::<u32>(a, 4) == rd::<u32>(b, 4),
        T_OBJECT_ID => memcmp(a.cast(), b.cast(), 12) == 0,
        T_DECIMAL128 => decimal128_eq(a, b),
        T_MAX_KEY | T_MIN_KEY => true,
        T_STRING => s_bytes(a) == s_bytes(b),
        // RegularExpression::operator== is noexcept.
        T_REGEX => crate::cxx::noexcept(|| regex_eq(a, b)),
        T_BINARY => v_bytes(a) == v_bytes(b),
        // BsonDocument::operator== is noexcept.
        T_DOCUMENT => crate::cxx::noexcept(|| doc_eq(rd(a, 0), rd(b, 0))),
        T_ARRAY => {
            let (x, y): (*const u8, *const u8) = (rd(a, 0), rd(b, 0));
            let n = arr_len(x);
            if n != arr_len(y) {
                return false;
            }
            (0..n).all(|i| bson_eq(arr_at(x, i), arr_at(y, i)))
        }
        T_UUID => memcmp(a.cast(), b.cast(), 16) == 0,
        _ => false,
    }
}

/// `realm::Timestamp::operator==`: nulls are equal to each other only.
unsafe fn timestamp_eq(a: *const u8, b: *const u8) -> bool {
    let (an, bn) = (rd::<u8>(a, 12) != 0, rd::<u8>(b, 12) != 0);
    if an && bn {
        return true;
    }
    if an != bn {
        return false;
    }
    rd::<i64>(a, 0) == rd::<i64>(b, 0) && rd::<i32>(a, 8) == rd::<i32>(b, 8)
}

/// `bool Bson::operator!=(const Bson&) const`
#[export_name = "_ZNK5realm4bson4BsonneERKS1_"]
pub unsafe extern "C-unwind" fn bson_ne(this: *const u8, other: *const u8) -> bool {
    !bson_eq(this, other)
}

macro_rules! holds {
    ($($name:ident $sym:literal $t:expr;)*) => {$(
        #[export_name = $sym]
        pub unsafe extern "C" fn $name(b: *const u8) -> bool {
            ty(b) == $t
        }
    )*};
}
holds! {
    holds_null "_ZN5realm4bson17holds_alternativeISt9nullopt_tEEbRKNS0_4BsonE" T_NULL;
    holds_int32 "_ZN5realm4bson17holds_alternativeIiEEbRKNS0_4BsonE" T_INT32;
    holds_int64 "_ZN5realm4bson17holds_alternativeIlEEbRKNS0_4BsonE" T_INT64;
    holds_bool "_ZN5realm4bson17holds_alternativeIbEEbRKNS0_4BsonE" T_BOOL;
    holds_double "_ZN5realm4bson17holds_alternativeIdEEbRKNS0_4BsonE" T_DOUBLE;
    holds_string "_ZN5realm4bson17holds_alternativeINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEEEbRKNS0_4BsonE" T_STRING;
    holds_binary "_ZN5realm4bson17holds_alternativeISt6vectorIcSaIcEEEEbRKNS0_4BsonE" T_BINARY;
    holds_datetime "_ZN5realm4bson17holds_alternativeINS_9TimestampEEEbRKNS0_4BsonE" T_DATETIME;
    holds_object_id "_ZN5realm4bson17holds_alternativeINS_8ObjectIdEEEbRKNS0_4BsonE" T_OBJECT_ID;
    holds_decimal "_ZN5realm4bson17holds_alternativeINS_10Decimal128EEEbRKNS0_4BsonE" T_DECIMAL128;
    holds_regex "_ZN5realm4bson17holds_alternativeINS0_17RegularExpressionEEEbRKNS0_4BsonE" T_REGEX;
    holds_min_key "_ZN5realm4bson17holds_alternativeINS0_6MinKeyEEEbRKNS0_4BsonE" T_MIN_KEY;
    holds_max_key "_ZN5realm4bson17holds_alternativeINS0_6MaxKeyEEEbRKNS0_4BsonE" T_MAX_KEY;
    holds_document "_ZN5realm4bson17holds_alternativeINS0_12BsonDocumentEEEbRKNS0_4BsonE" T_DOCUMENT;
    holds_array "_ZN5realm4bson17holds_alternativeINS0_9BsonArrayEEEbRKNS0_4BsonE" T_ARRAY;
    holds_timestamp "_ZN5realm4bson17holds_alternativeINS0_14MongoTimestampEEEbRKNS0_4BsonE" T_TIMESTAMP;
    holds_uuid "_ZN5realm4bson17holds_alternativeINS_4UUIDEEEbRKNS0_4BsonE" T_UUID;
}
