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
//!
//! ## Pointer terms
//!
//! A *constructed* `Bson`, `Document` or `Array` is one the C++ (or this
//! module) has built and not yet destroyed. A *table* pointer is the
//! `_Hashtable` of a constructed document: every node reachable from
//! `before_begin` is a live `operator new` block of `NODE_SIZE` bytes owned
//! by that table, and every bucket slot is null or points at the node (or
//! `before_begin`) preceding the bucket's first node. The table is
//! self-referential (`buckets` may point at `single_bucket`, a slot at
//! `before_begin`), so mutation goes through raw pointers, never `&mut`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of, ManuallyDrop};
use core::ptr::{addr_of_mut, null_mut};

use crate::abi::decimal::Decimal128;
use crate::bson_regex::{regex_options, regex_pattern};
use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::{StdString, StdVec};
use crate::serializer::s_move_construct;
use crate::types::Timestamp;
use crate::unicode::{std_string_dispose, std_string_from_bytes};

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
pub(crate) const DOC_SIZE: usize = 80;
const VEC_SIZE: usize = size_of::<Array>();

#[allow(clashing_extern_declarations)]
extern "C" {
    #[link_name = "_ZSt11_Hash_bytesPKvmm"]
    fn hash_bytes(p: *const u8, len: usize, seed: usize) -> usize;
    #[link_name = "_ZNKSt8__detail20_Prime_rehash_policy14_M_need_rehashEmmm"]
    fn need_rehash(policy: *const RehashPolicy, n_bkt: usize, n_elt: usize, n_ins: usize) -> NeedRehash;
}

/// `std::pair<bool, std::size_t>`, returned in registers.
#[repr(C)]
struct NeedRehash {
    rehash: bool,
    n: usize,
}

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

/// `realm::bson::Bson`: the type tag, then the union.
#[repr(C)]
pub(crate) struct Bson {
    ty: u32,
    val: Val,
}
const _: () = assert!(size_of::<Bson>() == BSON_SIZE);
const _: () = assert!(offset_of!(Bson, val) == B_VAL);

/// What a `Bson` holds, borrowed: the union member its type tag names.
#[derive(Clone, Copy)]
pub(crate) enum View<'a> {
    Null,
    Int32(i32),
    Int64(i64),
    Bool(bool),
    Double(f64),
    String(&'a [u8]),
    Binary(&'a [u8]),
    /// `MongoTimestamp`: seconds, then increment.
    Timestamp([u32; 2]),
    Datetime(Timestamp),
    ObjectId([u8; 12]),
    Decimal128(Decimal128),
    Regex { pattern: &'a [u8], options: i32 },
    MaxKey,
    MinKey,
    Document(&'a Document),
    Array(&'a Array),
    Uuid([u8; 16]),
    /// A tag no `Bson::Type` names; the C++ prints nothing for it.
    Other,
}

/// Constructors of the trivially copyable kinds. The rest of the union is
/// zero, as in the zeroed temporaries the parser builds them in.
impl Bson {
    const fn tagged(ty: u32) -> Bson {
        Bson { ty, val: Val { words: [0; 5] } }
    }
    pub(crate) const fn null() -> Bson {
        Bson::tagged(T_NULL)
    }
    pub(crate) const fn max_key() -> Bson {
        Bson::tagged(T_MAX_KEY)
    }
    pub(crate) const fn min_key() -> Bson {
        Bson::tagged(T_MIN_KEY)
    }
    pub(crate) fn int32(v: i32) -> Bson {
        let mut b = Bson::tagged(T_INT32);
        b.val.int32 = v;
        b
    }
    pub(crate) fn int64(v: i64) -> Bson {
        let mut b = Bson::tagged(T_INT64);
        b.val.int64 = v;
        b
    }
    pub(crate) fn boolean(v: bool) -> Bson {
        let mut b = Bson::tagged(T_BOOL);
        b.val.boolean = v;
        b
    }
    pub(crate) fn double(v: f64) -> Bson {
        let mut b = Bson::tagged(T_DOUBLE);
        b.val.double = v;
        b
    }
    /// `MongoTimestamp`: seconds, then increment.
    pub(crate) fn timestamp(v: [u32; 2]) -> Bson {
        let mut b = Bson::tagged(T_TIMESTAMP);
        b.val.mongo_ts = v;
        b
    }
    pub(crate) fn datetime(v: Timestamp) -> Bson {
        let mut b = Bson::tagged(T_DATETIME);
        b.val.datetime = v;
        b
    }
    pub(crate) fn object_id(v: [u8; 12]) -> Bson {
        let mut b = Bson::tagged(T_OBJECT_ID);
        b.val.object_id = v;
        b
    }
    pub(crate) fn decimal(v: Decimal128) -> Bson {
        let mut b = Bson::tagged(T_DECIMAL128);
        b.val.decimal = v;
        b
    }
    pub(crate) fn uuid(v: [u8; 16]) -> Bson {
        let mut b = Bson::tagged(T_UUID);
        b.val.uuid = v;
        b
    }

    /// The member that `ty` says is constructed.
    pub(crate) fn view(&self) -> View<'_> {
        let v = &self.val;
        // SAFETY (every union read below): a `&Bson` is a constructed `Bson`,
        // whose `ty` names the constructed union member; a document or array
        // pointer is the live `unique_ptr` the value owns.
        match self.ty {
            T_NULL => View::Null,
            // SAFETY: see above.
            T_INT32 => View::Int32(unsafe { v.int32 }),
            // SAFETY: see above.
            T_INT64 => View::Int64(unsafe { v.int64 }),
            // SAFETY: see above.
            T_BOOL => View::Bool(unsafe { v.boolean }),
            // SAFETY: see above.
            T_DOUBLE => View::Double(unsafe { v.double }),
            // SAFETY: see above.
            T_STRING => View::String(unsafe { v.string.as_bytes() }),
            // SAFETY: see above.
            T_BINARY => View::Binary(unsafe { v.binary.as_slice() }),
            // SAFETY: see above.
            T_TIMESTAMP => View::Timestamp(unsafe { v.mongo_ts }),
            // SAFETY: see above.
            T_DATETIME => View::Datetime(unsafe { v.datetime }),
            // SAFETY: see above.
            T_OBJECT_ID => View::ObjectId(unsafe { v.object_id }),
            // SAFETY: see above.
            T_DECIMAL128 => View::Decimal128(unsafe { v.decimal }),
            T_REGEX => {
                // SAFETY: see above.
                let r = unsafe { &v.regex };
                View::Regex { pattern: r.pattern.as_bytes(), options: r.options }
            }
            T_MAX_KEY => View::MaxKey,
            T_MIN_KEY => View::MinKey,
            // SAFETY: see above.
            T_DOCUMENT => View::Document(unsafe { &*v.document }),
            // SAFETY: see above.
            T_ARRAY => View::Array(unsafe { &*v.array }),
            // SAFETY: see above.
            T_UUID => View::Uuid(unsafe { v.uuid }),
            _ => View::Other,
        }
    }
}

/// `RegularExpression`: the pattern, then the option flags.
#[repr(C)]
struct Regex {
    pattern: StdString,
    options: i32,
}

/// The union of `Bson`. `ty` says which member is constructed; the scalar
/// members are trivially copyable and need no destruction.
#[repr(C)]
union Val {
    /// All 40 bytes, to start a scalar from zeros.
    words: [u64; 5],
    int32: i32,
    int64: i64,
    boolean: bool,
    double: f64,
    /// `MongoTimestamp { uint32_t seconds; uint32_t increment; }`
    mongo_ts: [u32; 2],
    datetime: Timestamp,
    object_id: [u8; 12],
    decimal: Decimal128,
    uuid: [u8; 16],
    string: ManuallyDrop<StdString>,
    binary: ManuallyDrop<StdVec<u8>>,
    regex: ManuallyDrop<Regex>,
    document: *mut Document,
    array: *mut Array,
}
const _: () = assert!(size_of::<Val>() == 40);
const _: () = assert!(offset_of!(Regex, options) == 32);

/// `BsonArray`
pub(crate) type Array = StdVec<Bson>;

/// `_Hash_node_base`
#[repr(C)]
struct NodeBase {
    next: *mut Node,
}
/// `_Hash_node<pair<const std::string, Bson>, true>`: the link, the pair,
/// then the cached hash code.
#[repr(C)]
struct Node {
    base: NodeBase,
    key: StdString,
    val: Bson,
    hash: usize,
}
const NODE_SIZE: usize = size_of::<Node>();
const _: () = assert!(offset_of!(Node, key) == 8);
const _: () = assert!(offset_of!(Node, val) == 40);
const _: () = assert!(offset_of!(Node, hash) == 88);
const _: () = assert!(NODE_SIZE == 96);

/// `_Prime_rehash_policy`
#[repr(C)]
#[derive(Clone, Copy)]
struct RehashPolicy {
    max_load_factor: f32,
    next_resize: usize,
}

/// `_Hashtable<std::string, pair<const std::string, Bson>, ...>`
#[repr(C)]
struct Hashtable {
    buckets: *mut *mut NodeBase,
    bucket_count: usize,
    before_begin: NodeBase,
    element_count: usize,
    policy: RehashPolicy,
    single_bucket: *mut NodeBase,
}
const _: () = assert!(offset_of!(Hashtable, bucket_count) == 8);
const _: () = assert!(offset_of!(Hashtable, before_begin) == 16);
const _: () = assert!(offset_of!(Hashtable, element_count) == 24);
const _: () = assert!(offset_of!(Hashtable, policy) == 32);
const _: () = assert!(offset_of!(Hashtable, single_bucket) == 48);
const _: () = assert!(size_of::<Hashtable>() == 56);

/// `BsonDocument` (`IndexedMap<Bson>`): the map, then the keys in insertion
/// order.
#[repr(C)]
pub(crate) struct Document {
    map: Hashtable,
    keys: StdVec<StdString>,
}
const _: () = assert!(offset_of!(Document, keys) == 56);
const _: () = assert!(size_of::<Document>() == DOC_SIZE);

// ---------------------------------------------------------------------------
// Raw access used by the parser and the printer
// ---------------------------------------------------------------------------

/// The type tag of the `Bson` at `b`.
///
/// # Safety
///
/// `b` points to a constructed `Bson`.
#[inline]
pub(crate) unsafe fn ty(b: *const u8) -> u32 {
    // SAFETY: the caller guarantees `b` is a constructed `Bson`.
    unsafe { (*b.cast::<Bson>()).ty }
}
/// Sets the type tag without touching the union.
///
/// # Safety
///
/// `b` points to writable `Bson` storage, and the union holds a constructed
/// member of type `t` (or `t` is a scalar type the caller fills next).
#[inline]
pub(crate) unsafe fn set_ty(b: *mut u8, t: u32) {
    // SAFETY: the caller guarantees `b` is writable `Bson` storage.
    unsafe { (*b.cast::<Bson>()).ty = t }
}
/// The address of the union of the `Bson` at `b`.
#[inline]
pub(crate) fn val(b: *const u8) -> *mut u8 {
    b.wrapping_add(B_VAL).cast_mut()
}

/// An `operator new` block that is freed if construction unwinds.
pub(crate) struct Block(pub(crate) *mut u8, pub(crate) usize);
impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: a `Block` is only made right after `operator_new(self.1)`
        // returned `self.0`, and forgotten once something else owns it.
        unsafe { operator_delete(self.0, self.1) }
    }
}

/// `std::hash<std::string>`
fn hash_string(k: &[u8]) -> usize {
    // SAFETY: `_Hash_bytes` only reads `k.len()` bytes from `k.as_ptr()`.
    unsafe { hash_bytes(k.as_ptr(), k.len(), 0xc70f6907) }
}

// ---------------------------------------------------------------------------
// std::vector<char>, std::vector<std::string>, std::vector<Bson>
// ---------------------------------------------------------------------------

/// Value-initializes the vector at `v`.
///
/// # Safety
///
/// `v` points to writable `std::vector` storage holding nothing to destroy.
pub(crate) unsafe fn v_init(v: *mut u8) {
    // SAFETY: the caller guarantees `v` is writable vector storage.
    unsafe { v.cast::<StdVec<u8>>().write(StdVec::EMPTY) }
}
/// `_M_deallocate(begin, cap)`: frees the buffer, leaving the elements (if
/// any) to the caller.
///
/// # Safety
///
/// `v` is a constructed vector whose elements are already destroyed; it is
/// not used again until reinitialized.
unsafe fn v_free<T>(v: *const StdVec<T>) {
    // SAFETY: the caller guarantees `v` is constructed.
    let v = unsafe { &*v };
    if !v.begin().is_null() {
        // SAFETY: a non-null buffer is one `operator new` block of
        // `capacity_bytes` bytes owned by the vector.
        unsafe { operator_delete(v.begin().cast(), v.capacity_bytes()) }
    }
}
/// The move constructor.
///
/// # Safety
///
/// `dst` is writable vector storage and `src` a constructed vector of the
/// same element type; `src` is left empty.
unsafe fn v_move<T>(dst: *mut StdVec<T>, src: *mut StdVec<T>) {
    // SAFETY: the caller guarantees both pointers; the buffer changes owner.
    unsafe {
        dst.write(src.read());
        src.write(StdVec::EMPTY);
    }
}
/// A fresh buffer of `n` elements, with nothing constructed yet.
fn v_allocate<T>(n: usize) -> StdVec<T> {
    let p = operator_new_elems::<T>(n);
    // SAFETY: `p` is a new block of `n` elements; none is constructed, so
    // `end == begin`.
    unsafe { StdVec::from_raw_parts(p, p, p.wrapping_add(n)) }
}
fn operator_new_elems<T>(n: usize) -> *mut T {
    // SAFETY: `operator new` has no precondition; it throws on failure.
    unsafe { operator_new(n * size_of::<T>()) }.cast()
}

/// `std::vector<char>(first, last)` / the copy constructor: exactly `n`
/// bytes (none when empty).
///
/// # Safety
///
/// `v` points to writable vector storage holding nothing to destroy.
pub(crate) unsafe fn vchar_from(v: *mut u8, bytes: &[u8]) {
    let v = v.cast::<StdVec<u8>>();
    // SAFETY: the caller guarantees `v` is writable. It is a valid empty
    // vector before anything allocates, as the C++'s is.
    unsafe { v.write(StdVec::EMPTY) };
    if bytes.is_empty() {
        return;
    }
    let n = bytes.len();
    let p = operator_new_elems::<u8>(n);
    // SAFETY: `p` is a new block of `n` bytes, filled from `bytes`; the
    // vector then owns it with all `n` bytes constructed.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), p, n);
        v.write(StdVec::from_raw_parts(p, p.add(n), p.add(n)));
    }
}
/// `std::vector<std::string>` copy constructor.
///
/// # Safety
///
/// `dst` is writable vector storage, `src` a constructed vector.
unsafe fn vstring_copy(dst: *mut StdVec<StdString>, src: *const StdVec<StdString>) {
    // SAFETY: the caller guarantees `src` is constructed.
    let src = unsafe { &*src };
    // SAFETY: the caller guarantees `dst` is writable; it is a valid empty
    // vector before anything allocates.
    unsafe { dst.write(StdVec::EMPTY) };
    if src.is_empty() {
        return;
    }
    // SAFETY: as above; the vector is complete from here on, so an unwind
    // destroys the strings built so far and frees the buffer (as the
    // vector's destructor does).
    unsafe { dst.write(v_allocate(src.len())) };
    let guard = VStringGuard(dst);
    for s in src.as_slice() {
        // SAFETY: `dst` is constructed and not full: it has `src.len()`
        // slots and fewer strings.
        unsafe {
            std_string_from_bytes((*dst).end().cast(), s.as_bytes());
            (*dst).grow_by_one();
        }
    }
    core::mem::forget(guard);
}
struct VStringGuard(*mut StdVec<StdString>);
impl Drop for VStringGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds a constructed vector being abandoned.
        unsafe { vstring_destroy(self.0) }
    }
}
/// `~vector<std::string>()`
///
/// # Safety
///
/// `v` points to a constructed vector, not used again.
unsafe fn vstring_destroy(v: *mut StdVec<StdString>) {
    // SAFETY: the caller guarantees `v` is constructed.
    for s in unsafe { (*v).as_mut_slice() } {
        // SAFETY: each element is a constructed string, destroyed once.
        unsafe { std_string_dispose((s as *mut StdString).cast()) };
    }
    // SAFETY: the strings are destroyed; the buffer goes next.
    unsafe { v_free(v) }
}
/// `push_back(const std::string&)`: the copy is built in the new buffer
/// before the old strings are moved over.
///
/// # Safety
///
/// `v` points to a constructed vector.
unsafe fn vstring_push_back(v: *mut StdVec<StdString>, k: &[u8]) {
    // SAFETY: the caller guarantees `v` is constructed.
    if !unsafe { (*v).is_full() } {
        // SAFETY: `end < cap`, so there is room for one string at `end`.
        unsafe {
            std_string_from_bytes((*v).end().cast(), k);
            (*v).grow_by_one();
        }
        return;
    }
    // SAFETY: as above.
    let len = unsafe { (*v).len() };
    let n = len + len.max(1);
    let p = operator_new_elems::<StdString>(n);
    let guard = Block(p.cast(), n * size_of::<StdString>());
    // SAFETY: `p` has `n > len` slots; slot `len` is unused.
    unsafe { std_string_from_bytes(p.add(len).cast(), k) };
    core::mem::forget(guard);
    // SAFETY: the old strings move to the first `len` slots of the new
    // buffer and are destroyed in place; the old buffer is then freed and
    // the vector takes the new one, with `len + 1` strings.
    unsafe {
        let old = (*v).begin();
        for i in 0..len {
            s_move_construct(p.add(i).cast(), old.add(i).cast());
            std_string_dispose(old.add(i).cast());
        }
        v_free(v);
        v.write(StdVec::from_raw_parts(p, p.add(len + 1), p.add(n)));
    }
}
/// Value-initializes the array at `a`.
///
/// # Safety
///
/// `a` points to writable vector storage holding nothing to destroy.
pub(crate) unsafe fn arr_init(a: *mut u8) {
    // SAFETY: the caller's guarantee.
    unsafe { v_init(a) }
}
/// `~vector<Bson>()`
///
/// # Safety
///
/// `a` points to a constructed array, not used again.
pub(crate) unsafe fn arr_destroy(a: *mut u8) {
    let a = a.cast::<Array>();
    // SAFETY: the caller guarantees `a` is constructed.
    for b in unsafe { (*a).as_mut_slice() } {
        // SAFETY: each element is constructed and destroyed once.
        unsafe { bson_destroy((b as *mut Bson).cast()) };
    }
    // SAFETY: the elements are destroyed; the buffer goes next.
    unsafe { v_free(a) }
}
/// The copy constructor (`Bson(const Bson&)` per element).
///
/// # Safety
///
/// `dst` is writable vector storage, `src` a constructed array.
unsafe fn arr_copy(dst: *mut Array, src: *const Array) {
    // SAFETY: the caller guarantees `src` is constructed.
    let src = unsafe { &*src };
    // SAFETY: the caller guarantees `dst` is writable; it is a valid empty
    // vector before anything allocates.
    unsafe { dst.write(StdVec::EMPTY) };
    if src.is_empty() {
        return;
    }
    // SAFETY: as above; from here on `dst` is a complete vector that the
    // guard destroys on unwind.
    unsafe { dst.write(v_allocate(src.len())) };
    let guard = ArrGuard(dst);
    for b in src.as_slice() {
        // SAFETY: `dst` has `src.len()` slots and fewer elements.
        unsafe {
            bson_copy_construct((*dst).end().cast(), (b as *const Bson).cast());
            (*dst).grow_by_one();
        }
    }
    core::mem::forget(guard);
}
struct ArrGuard(*mut Array);
impl Drop for ArrGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds a constructed array being abandoned.
        unsafe { arr_destroy(self.0.cast()) }
    }
}
/// `push_back(Bson&&)`: `_M_realloc_insert` grows to `size + max(size, 1)`,
/// move-constructs the new element, then relocates the old ones.
///
/// # Safety
///
/// `a` points to a constructed array and `b` to a constructed `Bson` not in
/// it; `b` is left null.
pub(crate) unsafe fn arr_push_back_move(a: *mut u8, b: *mut u8) {
    let a = a.cast::<Array>();
    // SAFETY: the caller guarantees `a` is constructed.
    if !unsafe { (*a).is_full() } {
        // SAFETY: `end < cap`, so there is room for one element.
        unsafe {
            bson_move_construct((*a).end().cast(), b);
            (*a).grow_by_one();
        }
        return;
    }
    // SAFETY: as above.
    let len = unsafe { (*a).len() };
    let n = len + len.max(1);
    let p = operator_new_elems::<Bson>(n);
    // SAFETY: the new element goes to slot `len`, the old ones move to the
    // first `len` slots and are destroyed in place (moves cannot throw);
    // the old buffer is then freed and the array takes the new one.
    unsafe {
        bson_move_construct(p.add(len).cast(), b);
        let old = (*a).begin();
        for i in 0..len {
            bson_move_construct(p.add(i).cast(), old.add(i).cast());
            bson_destroy(old.add(i).cast());
        }
        v_free(a);
        a.write(StdVec::from_raw_parts(p, p.add(len + 1), p.add(n)));
    }
}
/// `new BsonArray(std::move(v))`
///
/// # Safety
///
/// `src` points to a constructed array; it is left empty.
pub(crate) unsafe fn arr_new_move(src: *mut u8) -> *mut u8 {
    let p = operator_new_elems::<Array>(1);
    // SAFETY: `p` is a new block for one vector; the caller guarantees `src`.
    unsafe { v_move(p, src.cast()) };
    p.cast()
}
/// `std::unique_ptr<BsonArray>::reset()`
///
/// # Safety
///
/// `p` is null or an array from `operator new`, owned by the caller.
unsafe fn arr_delete(p: *mut Array) {
    if !p.is_null() {
        // SAFETY: the caller guarantees `p` is an owned, constructed array.
        unsafe {
            arr_destroy(p.cast());
            operator_delete(p.cast(), VEC_SIZE);
        }
    }
}

// ---------------------------------------------------------------------------
// _Hashtable<std::string, std::pair<const std::string, Bson>>
// ---------------------------------------------------------------------------

/// `__small_size_threshold()` for `std::hash<std::string>` (not a fast hash).
const H_SMALL_SIZE: usize = 20;

impl Hashtable {
    fn len(&self) -> usize {
        self.element_count
    }
    /// The first node in list order, or null.
    fn first(&self) -> *mut Node {
        self.before_begin.next
    }
    /// The nodes in list order.
    fn nodes(&self) -> Nodes<'_> {
        Nodes { n: self.first(), _t: core::marker::PhantomData }
    }
    /// The node of `k` (`find`): a linear scan up to the small-size
    /// threshold, then the bucket of the cached hash. Keys are unique, so
    /// both find the same node; neither allocates.
    fn find(&self, k: &[u8]) -> Option<&Node> {
        let n = self.find_ptr(k);
        // SAFETY: `find_ptr` returns null or a live node of this table,
        // which lives as long as the table is borrowed.
        (!n.is_null()).then(|| unsafe { &*n })
    }
    /// [`Hashtable::find`] as the node pointer stored in the table, so a
    /// caller that owns the table mutably may write through it.
    fn find_ptr(&self, k: &[u8]) -> *mut Node {
        if self.len() <= H_SMALL_SIZE {
            let mut n = self.first();
            while !n.is_null() {
                // SAFETY: every node reachable from `before_begin` is live
                // (the table invariant).
                let node = unsafe { &*n };
                if node.key.as_bytes() == k {
                    return n;
                }
                n = node.base.next;
            }
            return null_mut();
        }
        let code = hash_string(k);
        let bkt = code % self.bucket_count;
        // SAFETY: `buckets` holds `bucket_count` slots (the table invariant).
        let prev = unsafe { *self.buckets.add(bkt) };
        if prev.is_null() {
            return null_mut();
        }
        // SAFETY: a non-null slot points at the node base preceding the
        // bucket's first node, which is a live node.
        let mut n = unsafe { (*prev).next };
        loop {
            // SAFETY: `n` is a live node of this table.
            let node = unsafe { &*n };
            if node.hash == code && node.key.as_bytes() == k {
                return n;
            }
            let next = node.base.next;
            // SAFETY: `next` is null or a live node of this table.
            if next.is_null() || unsafe { (*next).hash } % self.bucket_count != bkt {
                return null_mut();
            }
            n = next;
        }
    }
    /// `_Equality::_M_equal`: every node of `self` has an equal node (key,
    /// then value) in `other`, visited in `self`'s list order.
    fn equal(&self, other: &Hashtable) -> bool {
        if self.len() != other.len() {
            return false;
        }
        self.nodes().all(|x| match other.find(x.key.as_bytes()) {
            Some(y) => bson_eq_ref(&y.val, &x.val),
            None => false,
        })
    }
}

/// The nodes of a table in list order.
struct Nodes<'a> {
    n: *mut Node,
    _t: core::marker::PhantomData<&'a Hashtable>,
}
impl<'a> Iterator for Nodes<'a> {
    type Item = &'a Node;
    fn next(&mut self) -> Option<&'a Node> {
        if self.n.is_null() {
            return None;
        }
        // SAFETY: every node reachable from `before_begin` is live for as
        // long as the table is borrowed (the table invariant).
        let n = unsafe { &*self.n };
        self.n = n.base.next;
        Some(n)
    }
}

/// The address of the table's `before_begin`, as bucket slots hold it.
fn before_begin(h: *mut Hashtable) -> *mut NodeBase {
    h.cast::<u8>().wrapping_add(offset_of!(Hashtable, before_begin)).cast()
}
/// The address of the table's single inline bucket.
fn single_bucket(h: *mut Hashtable) -> *mut *mut NodeBase {
    h.cast::<u8>().wrapping_add(offset_of!(Hashtable, single_bucket)).cast()
}

/// The default constructor.
///
/// # Safety
///
/// `h` points to writable table storage holding nothing to destroy.
unsafe fn h_init(h: *mut Hashtable) {
    // SAFETY: the caller guarantees `h` is writable.
    unsafe {
        h.write(Hashtable {
            buckets: single_bucket(h),
            bucket_count: 1,
            before_begin: NodeBase { next: null_mut() },
            element_count: 0,
            policy: RehashPolicy { max_load_factor: 1.0, next_resize: 0 },
            single_bucket: null_mut(),
        });
        // `_Prime_rehash_policy` has 4 bytes of padding after the float;
        // the C++ default constructor leaves them as the zeroed object.
        h.cast::<u8>().add(offset_of!(Hashtable, policy) + 4).cast::<u32>().write(0);
    }
}

/// `_M_allocate_buckets(n)`: the inline single bucket, or `n` zeroed slots.
///
/// # Safety
///
/// `h` points to a writable table.
unsafe fn h_allocate_buckets(h: *mut Hashtable, n: usize) -> *mut *mut NodeBase {
    if n == 1 {
        // SAFETY: the caller guarantees `h` is writable.
        unsafe { (*h).single_bucket = null_mut() };
        return single_bucket(h);
    }
    let p = operator_new_elems::<*mut NodeBase>(n);
    // SAFETY: `p` is a new block of `n` slots.
    unsafe { core::ptr::write_bytes(p, 0, n) };
    p
}
/// `_M_deallocate_buckets(b, n)`
///
/// # Safety
///
/// `b` is `h`'s single bucket or a bucket array of `n` slots it owns.
unsafe fn h_deallocate_buckets(h: *mut Hashtable, b: *mut *mut NodeBase, n: usize) {
    if b != single_bucket(h) {
        // SAFETY: the caller guarantees `b` is an owned array of `n` slots.
        unsafe { operator_delete(b.cast(), n * size_of::<*mut NodeBase>()) }
    }
}

/// `~_Hashtable()`: `clear()` (each node: the `Bson`, then the key, then
/// the node), then the bucket array.
///
/// # Safety
///
/// `h` is a table pointer, not used again.
unsafe fn h_destroy(h: *mut Hashtable) {
    // SAFETY: the caller guarantees `h` is a table; each node is destroyed
    // once, after its successor has been read.
    unsafe {
        let mut n = (*h).before_begin.next;
        while !n.is_null() {
            let next = (*n).base.next;
            bson_destroy(addr_of_mut!((*n).val).cast());
            std_string_dispose(addr_of_mut!((*n).key).cast());
            operator_delete(n.cast(), NODE_SIZE);
            n = next;
        }
        core::ptr::write_bytes((*h).buckets, 0, (*h).bucket_count);
        (*h).element_count = 0;
        (*h).before_begin.next = null_mut();
        h_deallocate_buckets(h, (*h).buckets, (*h).bucket_count);
    }
}

/// `_M_rehash_aux(n, true_type)`
///
/// # Safety
///
/// `h` is a table pointer.
unsafe fn h_rehash(h: *mut Hashtable, bkt_count: usize) {
    // SAFETY: the caller guarantees `h` is a table. Each node is relinked
    // into `new_buckets` (`bkt_count` slots); `bb` is the table's own
    // `before_begin`. The old bucket array is freed last.
    unsafe {
        let new_buckets = h_allocate_buckets(h, bkt_count);
        let mut p = (*h).before_begin.next;
        let bb = before_begin(h);
        (*h).before_begin.next = null_mut();
        let mut bbegin_bkt = 0usize;
        while !p.is_null() {
            let next = (*p).base.next;
            let bkt = (*p).hash % bkt_count;
            if (*new_buckets.add(bkt)).is_null() {
                (*p).base.next = (*h).before_begin.next;
                (*h).before_begin.next = p;
                *new_buckets.add(bkt) = bb;
                if !(*p).base.next.is_null() {
                    *new_buckets.add(bbegin_bkt) = p.cast();
                }
                bbegin_bkt = bkt;
            } else {
                let prev = *new_buckets.add(bkt);
                (*p).base.next = (*prev).next;
                (*prev).next = p;
            }
            p = next;
        }
        h_deallocate_buckets(h, (*h).buckets, (*h).bucket_count);
        (*h).bucket_count = bkt_count;
        (*h).buckets = new_buckets;
    }
}

/// `_M_insert_unique_node(bkt, code, node)`
///
/// # Safety
///
/// `h` is a table pointer and `node` a live, unlinked node whose key is not
/// in the table; the table takes ownership.
unsafe fn h_insert_unique_node(h: *mut Hashtable, code: usize, node: *mut Node) {
    // SAFETY: the caller guarantees `h` is a table.
    let (saved, r) = unsafe {
        let saved = (*h).policy.next_resize;
        (saved, need_rehash(addr_of_mut!((*h).policy), (*h).bucket_count, (*h).element_count, 1))
    };
    if r.rehash {
        let guard = RehashGuard(h, saved);
        // SAFETY: as above.
        unsafe { h_rehash(h, r.n) };
        core::mem::forget(guard);
    }
    // SAFETY: as above; `node` is linked at the front of its bucket, or at
    // the front of the list (and its successor's bucket redirected to it).
    unsafe {
        (*node).hash = code;
        let bkt = code % (*h).bucket_count;
        let buckets = (*h).buckets;
        let slot = *buckets.add(bkt);
        if !slot.is_null() {
            (*node).base.next = (*slot).next;
            (*slot).next = node;
        } else {
            (*node).base.next = (*h).before_begin.next;
            (*h).before_begin.next = node;
            let next = (*node).base.next;
            if !next.is_null() {
                *buckets.add((*next).hash % (*h).bucket_count) = node.cast();
            }
            *buckets.add(bkt) = before_begin(h);
        }
        (*h).element_count += 1;
    }
}
/// `_M_rehash`'s catch: restore the policy state.
struct RehashGuard(*mut Hashtable, usize);
impl Drop for RehashGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds the table being rehashed.
        unsafe { (*self.0).policy.next_resize = self.1 }
    }
}

/// `unordered_map::operator[](const key_type&)` for an absent key: the node
/// (96 bytes, then the key's copy, then `Bson()`) is built before the
/// rehash check.
///
/// # Safety
///
/// `h` is a table pointer without key `k`.
unsafe fn h_insert_default(h: *mut Hashtable, k: &[u8]) -> *mut Node {
    let code = hash_string(k);
    let n = operator_new_elems::<Node>(1);
    let guard = Block(n.cast(), NODE_SIZE);
    // SAFETY: `n` is a new node block; the key is built first, then the
    // null value (a bare tag).
    unsafe {
        std_string_from_bytes(addr_of_mut!((*n).key).cast(), k);
        core::mem::forget(guard);
        (*n).val.ty = T_NULL;
    }
    let guard = NodeGuard(n);
    // SAFETY: the caller guarantees `h` is a table without `k`.
    unsafe { h_insert_unique_node(h, code, n) };
    core::mem::forget(guard);
    n
}
/// `_Scoped_node`: an unlinked node destroyed and freed on unwind.
struct NodeGuard(*mut Node);
impl Drop for NodeGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds a constructed node nothing else owns.
        unsafe {
            bson_destroy(addr_of_mut!((*self.0).val).cast());
            std_string_dispose(addr_of_mut!((*self.0).key).cast());
            operator_delete(self.0.cast(), NODE_SIZE);
        }
    }
}

/// The copy constructor (`_M_assign`): buckets first, then the nodes in
/// list order, each with the source's cached hash code.
///
/// # Safety
///
/// `dst` is writable table storage, `src` a table pointer.
unsafe fn h_copy(dst: *mut Hashtable, src: *const Hashtable) {
    // SAFETY: the caller guarantees `src` is a table.
    let src = unsafe { &*src };
    // SAFETY: the caller guarantees `dst` is writable. The policy is copied
    // as 16 raw bytes, padding included, as the C++ copies it.
    unsafe {
        (*dst).buckets = null_mut();
        (*dst).bucket_count = src.bucket_count;
        (*dst).before_begin.next = null_mut();
        (*dst).element_count = src.element_count;
        core::ptr::copy_nonoverlapping(&src.policy, addr_of_mut!((*dst).policy), 1);
        (*dst).single_bucket = null_mut();
        let buckets = h_allocate_buckets(dst, src.bucket_count);
        (*dst).buckets = buckets;
    }
    let guard = HCopyGuard(dst);
    let mut prev: *mut Node = null_mut();
    for s in src.nodes() {
        let n = operator_new_elems::<Node>(1);
        let nguard = Block(n.cast(), NODE_SIZE);
        // SAFETY: `n` is a new node block: the key, then the value, are
        // built in it (the key is destroyed if the value's copy unwinds).
        unsafe {
            std_string_from_bytes(addr_of_mut!((*n).key).cast(), s.key.as_bytes());
            let kguard = StrGuard(addr_of_mut!((*n).key));
            bson_copy_construct(addr_of_mut!((*n).val).cast(), (&raw const s.val).cast());
            core::mem::forget(kguard);
        }
        core::mem::forget(nguard);
        // SAFETY: `dst` is a table under construction with
        // `src.bucket_count` slots; `n` is appended after `prev`.
        unsafe {
            (*n).base.next = null_mut();
            (*n).hash = s.hash;
            let buckets = (*dst).buckets;
            let bkt = (*n).hash % (*dst).bucket_count;
            if prev.is_null() {
                (*dst).before_begin.next = n;
                *buckets.add(bkt) = before_begin(dst);
            } else {
                (*prev).base.next = n;
                if (*buckets.add(bkt)).is_null() {
                    *buckets.add(bkt) = prev.cast();
                }
            }
        }
        prev = n;
    }
    core::mem::forget(guard);
}
/// `_M_assign`'s catch: `clear()` and free the buckets.
struct HCopyGuard(*mut Hashtable);
impl Drop for HCopyGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds a table whose linked nodes are complete.
        unsafe { h_destroy(self.0) }
    }
}
struct StrGuard(*mut StdString);
impl Drop for StrGuard {
    fn drop(&mut self) {
        // SAFETY: the guard holds a constructed string nothing else owns.
        unsafe { std_string_dispose(self.0.cast()) }
    }
}

/// The move constructor: the single bucket cannot move, and the bucket
/// pointing at `_M_before_begin` must be redirected.
///
/// # Safety
///
/// `dst` is writable table storage, `src` a table pointer; `src` is left
/// empty.
unsafe fn h_move(dst: *mut Hashtable, src: *mut Hashtable) {
    // SAFETY: the caller guarantees both pointers. The bytes move as they
    // are, then the self-references are pointed at `dst`.
    unsafe {
        core::ptr::copy_nonoverlapping(src, dst, 1);
        if (*src).buckets == single_bucket(src) {
            (*dst).buckets = single_bucket(dst);
        }
        let b = (*dst).before_begin.next;
        if !b.is_null() {
            *(*dst).buckets.add((*b).hash % (*dst).bucket_count) = before_begin(dst);
        }
        // _M_reset()
        (*src).policy.next_resize = 0;
        (*src).bucket_count = 1;
        (*src).single_bucket = null_mut();
        (*src).buckets = single_bucket(src);
        (*src).before_begin.next = null_mut();
        (*src).element_count = 0;
    }
}

// ---------------------------------------------------------------------------
// BsonDocument (IndexedMap<Bson>)
// ---------------------------------------------------------------------------

impl Document {
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
    /// `m_keys[i]`
    pub(crate) fn key(&self, i: usize) -> &[u8] {
        self.keys.as_slice()[i].as_bytes()
    }
    /// `m_map.at(k)`: the keys vector and the map always agree.
    pub(crate) fn at(&self, k: &[u8]) -> &Bson {
        &self.map.find(k).expect("IndexedMap keys and map agree").val
    }
}

/// The default constructor.
///
/// # Safety
///
/// `d` points to writable document storage holding nothing to destroy.
pub(crate) unsafe fn doc_init(d: *mut u8) {
    let d = d.cast::<Document>();
    // SAFETY: the caller guarantees `d` is writable.
    unsafe {
        h_init(addr_of_mut!((*d).map));
        addr_of_mut!((*d).keys).write(StdVec::EMPTY);
    }
}
/// `~IndexedMap()`: the keys, then the map.
///
/// # Safety
///
/// `d` points to a constructed document, not used again.
pub(crate) unsafe fn doc_destroy(d: *mut u8) {
    let d = d.cast::<Document>();
    // SAFETY: the caller guarantees `d` is constructed.
    unsafe {
        vstring_destroy(addr_of_mut!((*d).keys));
        h_destroy(addr_of_mut!((*d).map));
    }
}
/// `IndexedMap::operator[](k)`: an existing value, or the key appended to
/// `m_keys` and then a new node.
///
/// # Safety
///
/// `d` points to a constructed document.
pub(crate) unsafe fn doc_index(d: *mut u8, k: &[u8]) -> *mut u8 {
    let d = d.cast::<Document>();
    // SAFETY: the caller guarantees `d` is constructed. The node pointer is
    // the one the table stores, so the value may be written through it.
    let n = unsafe { &*d }.map.find_ptr(k);
    if !n.is_null() {
        // SAFETY: `n` is a live node of the table.
        return unsafe { addr_of_mut!((*n).val).cast() };
    }
    // SAFETY: as above; `k` is absent from the map.
    unsafe {
        vstring_push_back(addr_of_mut!((*d).keys), k);
        addr_of_mut!((*h_insert_default(addr_of_mut!((*d).map), k)).val).cast()
    }
}
/// `BsonDocument(const BsonDocument&)`
///
/// # Safety
///
/// `dst` is writable document storage, `src` a constructed document.
unsafe fn doc_copy(dst: *mut Document, src: *const Document) {
    // SAFETY: the caller guarantees both pointers.
    unsafe { h_copy(addr_of_mut!((*dst).map), &raw const (*src).map) };
    let guard = HCopyGuard(dst.cast());
    // SAFETY: as above.
    unsafe { vstring_copy(addr_of_mut!((*dst).keys), &raw const (*src).keys) };
    core::mem::forget(guard);
}
/// `BsonDocument(BsonDocument&&)`
///
/// # Safety
///
/// `dst` is writable document storage, `src` a constructed document; `src`
/// is left empty.
pub(crate) unsafe fn doc_move(dst: *mut u8, src: *mut u8) {
    let (dst, src) = (dst.cast::<Document>(), src.cast::<Document>());
    // SAFETY: the caller guarantees both pointers.
    unsafe {
        h_move(addr_of_mut!((*dst).map), addr_of_mut!((*src).map));
        v_move(addr_of_mut!((*dst).keys), addr_of_mut!((*src).keys));
    }
}
/// `new BsonDocument(std::move(d))`
///
/// # Safety
///
/// `src` points to a constructed document; it is left empty.
pub(crate) unsafe fn doc_new_move(src: *mut u8) -> *mut u8 {
    let p = operator_new_elems::<Document>(1);
    // SAFETY: `p` is a new document block; the caller guarantees `src`.
    unsafe { doc_move(p.cast(), src) };
    p.cast()
}
/// `std::unique_ptr<BsonDocument>::reset()`
///
/// # Safety
///
/// `p` is null or a document from `operator new`, owned by the caller.
unsafe fn doc_delete(p: *mut Document) {
    if !p.is_null() {
        // SAFETY: the caller guarantees `p` is an owned, constructed document.
        unsafe {
            doc_destroy(p.cast());
            operator_delete(p.cast(), DOC_SIZE);
        }
    }
}

/// A stack `BsonDocument`/`BsonArray` copy of a document's or array's
/// value (`static_cast<BsonDocument>(b)`), destroyed in place.
pub(crate) struct DocCopy(pub(crate) [u64; DOC_SIZE / 8]);
impl DocCopy {
    /// # Safety
    ///
    /// `src` points to a constructed document; `self` holds nothing to
    /// destroy.
    pub(crate) unsafe fn of(&mut self, src: *const u8) {
        // SAFETY: `self.0` is document-sized storage; the caller guarantees `src`.
        unsafe { doc_copy(self.0.as_mut_ptr().cast(), src.cast()) }
    }
    pub(crate) fn p(&mut self) -> *mut u8 {
        self.0.as_mut_ptr().cast()
    }
}
pub(crate) struct ArrCopy(pub(crate) [u64; 3]);
impl ArrCopy {
    /// # Safety
    ///
    /// `src` points to a constructed array; `self` holds nothing to destroy.
    pub(crate) unsafe fn of(&mut self, src: *const u8) {
        // SAFETY: `self.0` is vector-sized storage; the caller guarantees `src`.
        unsafe { arr_copy(self.0.as_mut_ptr().cast(), src.cast()) }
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
///
/// # Safety
///
/// `b` points to a constructed `Bson`, not used again except to be
/// reassigned.
#[export_name = "_ZN5realm4bson4BsonD2Ev"]
pub unsafe extern "C" fn bson_destroy(b: *mut u8) {
    let b = b.cast::<Bson>();
    // SAFETY: the caller guarantees `b` is constructed, so `ty` names the
    // live member; owned pointers are nulled before their target goes.
    unsafe {
        let v = addr_of_mut!((*b).val);
        match (*b).ty {
            T_STRING => std_string_dispose(addr_of_mut!((*v).string).cast()),
            T_BINARY => v_free(addr_of_mut!((*v).binary).cast::<StdVec<u8>>()),
            T_REGEX => std_string_dispose(addr_of_mut!((*v).regex).cast()),
            T_DOCUMENT => doc_delete(core::mem::replace(&mut (*v).document, null_mut())),
            T_ARRAY => arr_delete(core::mem::replace(&mut (*v).array, null_mut())),
            _ => {}
        }
    }
}
/// # Safety
///
/// As [`bson_destroy`].
#[export_name = "_ZN5realm4bson4BsonD1Ev"]
pub unsafe extern "C" fn bson_d1(b: *mut u8) {
    // SAFETY: the caller's guarantee.
    unsafe { bson_destroy(b) }
}

/// `Bson& Bson::operator=(Bson&&)`
///
/// # Safety
///
/// `this` and `v` point to constructed `Bson`s; `v` is left in a moved-from
/// state that only destruction or assignment may follow.
#[export_name = "_ZN5realm4bson4BsonaSEOS1_"]
pub unsafe extern "C" fn bson_move_assign(this: *mut u8, v: *mut u8) -> *mut u8 {
    if this == v {
        return this;
    }
    let (dst, src) = (this.cast::<Bson>(), v.cast::<Bson>());
    // SAFETY: the caller guarantees both are constructed and distinct; the
    // old value is destroyed, then `src`'s live member (named by its tag)
    // moves over.
    unsafe {
        bson_destroy(this);
        let t = (*src).ty;
        (*dst).ty = t;
        let (d, s) = (addr_of_mut!((*dst).val), addr_of_mut!((*src).val));
        match t {
            T_BINARY => v_move(addr_of_mut!((*d).binary).cast::<StdVec<u8>>(), addr_of_mut!((*s).binary).cast()),
            T_REGEX => {
                let (dr, sr) = (addr_of_mut!((*d).regex).cast::<Regex>(), addr_of_mut!((*s).regex).cast::<Regex>());
                s_move_construct(addr_of_mut!((*dr).pattern).cast(), addr_of_mut!((*sr).pattern).cast());
                (*dr).options = (*sr).options;
            }
            T_STRING => s_move_construct(addr_of_mut!((*d).string).cast(), addr_of_mut!((*s).string).cast()),
            T_DOCUMENT => (*d).document = core::mem::replace(&mut (*s).document, null_mut()),
            T_ARRAY => (*d).array = core::mem::replace(&mut (*s).array, null_mut()),
            _ => core::ptr::copy_nonoverlapping(s.cast::<u8>(), d.cast::<u8>(), scalar_size(t)),
        }
    }
    this
}

/// `Bson& Bson::operator=(const Bson&)`
///
/// # Safety
///
/// `this` and `v` point to constructed `Bson`s.
#[export_name = "_ZN5realm4bson4BsonaSERKS1_"]
pub unsafe extern "C-unwind" fn bson_copy_assign(this: *mut u8, v: *const u8) -> *mut u8 {
    if this.cast_const() == v {
        return this;
    }
    let (dst, src) = (this.cast::<Bson>(), v.cast::<Bson>());
    // SAFETY: the caller guarantees both are constructed and distinct; the
    // old value is destroyed, then `src`'s live member is copied. A copy
    // that unwinds leaves the tag set and the member unconstructed, as the
    // C++ does.
    unsafe {
        bson_destroy(this);
        let t = (*src).ty;
        (*dst).ty = t;
        let (d, s) = (addr_of_mut!((*dst).val), &raw const (*src).val);
        match t {
            T_BINARY => vchar_from(addr_of_mut!((*d).binary).cast(), (*s).binary.as_slice()),
            T_REGEX => {
                let (dr, sr) = (addr_of_mut!((*d).regex).cast::<Regex>(), &*(&raw const (*s).regex).cast::<Regex>());
                std_string_from_bytes(addr_of_mut!((*dr).pattern).cast(), sr.pattern.as_bytes());
                (*dr).options = sr.options;
            }
            T_STRING => std_string_from_bytes(addr_of_mut!((*d).string).cast(), (*s).string.as_bytes()),
            T_DOCUMENT => {
                let p = operator_new_elems::<Document>(1);
                let guard = Block(p.cast(), DOC_SIZE);
                doc_copy(p, (*s).document);
                core::mem::forget(guard);
                (*d).document = p;
            }
            T_ARRAY => {
                let p = operator_new_elems::<Array>(1);
                let guard = Block(p.cast(), VEC_SIZE);
                arr_copy(p, (*s).array);
                core::mem::forget(guard);
                (*d).array = p;
            }
            _ => core::ptr::copy_nonoverlapping(s.cast::<u8>(), d.cast::<u8>(), scalar_size(t)),
        }
    }
    this
}

/// `Bson::Bson(const Bson&)`: null, then the copy assignment.
///
/// # Safety
///
/// `this` is writable `Bson` storage holding nothing to destroy; `v` is a
/// constructed `Bson`.
#[export_name = "_ZN5realm4bson4BsonC2ERKS1_"]
pub unsafe extern "C-unwind" fn bson_copy_construct(this: *mut u8, v: *const u8) {
    // SAFETY: a null tag makes `this` a constructed (null) `Bson`.
    unsafe {
        set_ty(this, T_NULL);
        bson_copy_assign(this, v);
    }
}
/// # Safety
///
/// As [`bson_copy_construct`].
#[export_name = "_ZN5realm4bson4BsonC1ERKS1_"]
pub unsafe extern "C-unwind" fn bson_copy_c1(this: *mut u8, v: *const u8) {
    // SAFETY: the caller's guarantee.
    unsafe { bson_copy_construct(this, v) }
}
/// `Bson::Bson(Bson&&)`
///
/// # Safety
///
/// `this` is writable `Bson` storage holding nothing to destroy; `v` is a
/// constructed `Bson`, left moved-from.
#[export_name = "_ZN5realm4bson4BsonC2EOS1_"]
pub unsafe extern "C" fn bson_move_construct(this: *mut u8, v: *mut u8) {
    // SAFETY: a null tag makes `this` a constructed (null) `Bson`.
    unsafe {
        set_ty(this, T_NULL);
        bson_move_assign(this, v);
    }
}
/// # Safety
///
/// As [`bson_move_construct`].
#[export_name = "_ZN5realm4bson4BsonC1EOS1_"]
pub unsafe extern "C" fn bson_move_c1(this: *mut u8, v: *mut u8) {
    // SAFETY: the caller's guarantee.
    unsafe { bson_move_construct(this, v) }
}

/// `Bson::Type Bson::type() const`
///
/// # Safety
///
/// `this` points to a constructed `Bson`.
#[export_name = "_ZNK5realm4bson4Bson4typeEv"]
pub unsafe extern "C" fn bson_type(this: *const u8) -> u32 {
    // SAFETY: the caller's guarantee.
    unsafe { ty(this) }
}

/// A `std::string` built in place and disposed on drop. It must not move
/// once built: a short string points into its own local buffer.
#[repr(C, align(8))]
struct LocalString(core::mem::MaybeUninit<[u8; 32]>);
impl LocalString {
    fn bytes(&self) -> &[u8] {
        // SAFETY: a `LocalString` is only dropped or read after
        // `regex_pattern` built it (see `regex_eq`).
        unsafe { &*(&raw const self.0).cast::<StdString>() }.as_bytes()
    }
}
impl Drop for LocalString {
    fn drop(&mut self) {
        // SAFETY: the string was built in place and is destroyed once.
        unsafe { std_string_dispose((&raw mut self.0).cast()) }
    }
}

/// `operator==(const RegularExpression&, const RegularExpression&)`: the
/// right pattern copy is made first, and the left one destroyed first.
fn regex_eq(a: &Regex, b: &Regex) -> bool {
    let mut rp = core::mem::MaybeUninit::<LocalString>::uninit();
    // SAFETY: `regex_pattern` builds the pattern copy of the constructed
    // regular expression `b` into the 32 bytes at `rp`, which stay put.
    let rp = unsafe {
        regex_pattern(rp.as_mut_ptr().cast(), (b as *const Regex).cast());
        rp.assume_init_mut()
    };
    let mut lp = core::mem::MaybeUninit::<LocalString>::uninit();
    // SAFETY: as above, for `a` into `lp`.
    let lp = unsafe {
        regex_pattern(lp.as_mut_ptr().cast(), (a as *const Regex).cast());
        lp.assume_init_mut()
    };
    // SAFETY: `regex_options` reads the option flags of a constructed
    // regular expression.
    let eq = lp.bytes() == rp.bytes()
        && unsafe { regex_options((a as *const Regex).cast()) == regex_options((b as *const Regex).cast()) };
    // SAFETY: each string is dropped once, in place, left first.
    unsafe {
        core::ptr::drop_in_place(lp);
        core::ptr::drop_in_place(rp);
    }
    eq
}

/// `bool Bson::operator==(const Bson&) const`
///
/// # Safety
///
/// `this` and `other` point to constructed `Bson`s.
#[export_name = "_ZNK5realm4bson4BsoneqERKS1_"]
pub unsafe extern "C-unwind" fn bson_eq(this: *const u8, other: *const u8) -> bool {
    // SAFETY: the caller guarantees both are constructed.
    unsafe { bson_eq_ref(&*this.cast::<Bson>(), &*other.cast::<Bson>()) }
}

fn bson_eq_ref(x: &Bson, y: &Bson) -> bool {
    let t = x.ty;
    if t != y.ty {
        return false;
    }
    let (a, b) = (&x.val, &y.val);
    // SAFETY (each arm): both tags are `t`, so the member read is the
    // constructed one; owned documents and arrays are live while their
    // `Bson` is.
    match t {
        T_NULL => true,
        // SAFETY: see above.
        T_INT32 => unsafe { a.int32 == b.int32 },
        // SAFETY: see above.
        T_INT64 => unsafe { a.int64 == b.int64 },
        // SAFETY: see above.
        T_BOOL => unsafe { a.boolean == b.boolean },
        // SAFETY: see above.
        T_DOUBLE => unsafe { a.double == b.double },
        // SAFETY: see above.
        T_DATETIME => timestamp_eq(unsafe { &a.datetime }, unsafe { &b.datetime }),
        // SAFETY: see above.
        T_TIMESTAMP => unsafe { a.mongo_ts == b.mongo_ts },
        // SAFETY: see above.
        T_OBJECT_ID => unsafe { a.object_id == b.object_id },
        // SAFETY: see above; `Decimal128::operator==` reads both values.
        T_DECIMAL128 => unsafe { crate::decimal128::eq(&*(a as *const Val).cast(), &*(b as *const Val).cast()) },
        T_MAX_KEY | T_MIN_KEY => true,
        // SAFETY: see above.
        T_STRING => unsafe { a.string.as_bytes() == b.string.as_bytes() },
        // RegularExpression::operator== is noexcept.
        // SAFETY: see above.
        T_REGEX => crate::cxx::noexcept(|| regex_eq(unsafe { &a.regex }, unsafe { &b.regex })),
        // SAFETY: see above.
        T_BINARY => unsafe { a.binary.as_slice() == b.binary.as_slice() },
        // BsonDocument::operator== (the maps only, not the key order) is noexcept.
        // SAFETY: see above.
        T_DOCUMENT => crate::cxx::noexcept(|| unsafe { (*a.document).map.equal(&(*b.document).map) }),
        T_ARRAY => {
            // SAFETY: see above.
            let (p, q) = unsafe { (&*a.array, &*b.array) };
            p.len() == q.len() && p.as_slice().iter().zip(q.as_slice()).all(|(e, f)| bson_eq_ref(e, f))
        }
        // SAFETY: see above.
        T_UUID => unsafe { a.uuid == b.uuid },
        _ => false,
    }
}

/// `realm::Timestamp::operator==`: nulls are equal to each other only.
fn timestamp_eq(a: &Timestamp, b: &Timestamp) -> bool {
    if a.is_null && b.is_null {
        return true;
    }
    if a.is_null != b.is_null {
        return false;
    }
    a.seconds == b.seconds && a.nanoseconds == b.nanoseconds
}

/// `bool Bson::operator!=(const Bson&) const`
///
/// # Safety
///
/// As [`bson_eq`].
#[export_name = "_ZNK5realm4bson4BsonneERKS1_"]
pub unsafe extern "C-unwind" fn bson_ne(this: *const u8, other: *const u8) -> bool {
    // SAFETY: the caller's guarantee.
    !unsafe { bson_eq(this, other) }
}

macro_rules! holds {
    ($($name:ident $sym:literal $t:expr;)*) => {$(
        /// # Safety
        ///
        /// `b` points to a constructed `Bson`.
        #[export_name = $sym]
        pub unsafe extern "C" fn $name(b: *const u8) -> bool {
            // SAFETY: the caller's guarantee.
            unsafe { ty(b) == $t }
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
