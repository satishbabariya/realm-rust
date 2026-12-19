//! Port of `upstream/src/realm/array_timestamp.cpp`.
//!
//! An `ArrayTimestamp` leaf is a two-slot `HasRefs` array whose children are a
//! nullable seconds array (`ArrayIntNull`, slot 0) and a plain nanoseconds array
//! (`ArrayInteger`, slot 1). What reaches the file: the root and child creation
//! order in `create()`, the `avoid_null_collision` call before every non-null
//! seconds write (it may rewrite the null sentinel and widen), and the `0`
//! nanoseconds written for a null insert.
//!
//! ## Symbols
//!
//! The C++ object was the sole definer of 18 symbols. 14 are defined here: both
//! constructors, `create`, `init_from_mem`, `set`, `insert`, `verify`, the six
//! `find_first<Cond>` specialisations and `find_first_in_range`. The other four
//! are weak `ArrayIntNull::find_first<Cond>(std::optional<long>, ...)`
//! instantiations that no other object references; they are mirrored as a
//! private scan (`int_null_find_first`). The class's vtable has no key function
//! and is a COMDAT every user emits, so it is referenced, not defined.
//!
//! ## Layout (`layout.rs`, measured by the probe)
//!
//! `ArrayTimestamp : public ArrayPayload, private Array` — ArrayPayload vptr at 0,
//! `Array` at 8 (its ArrayParent at 0x40), `m_seconds` at 0x78, `m_nanoseconds`
//! at 0xf0; 0x168 bytes. Both members are `Array` + `ArrayPayload` (0x78 bytes)
//! with the `Array` at offset 0.

use crate::abi::array::{create_static, ArrayPtr, MemRef};
use crate::abi::layout as L;

const ARRAY_BASE: usize = L::ArrayTimestamp_ARRAY_BASE;
const SECONDS: usize = L::ArrayTimestamp_m_seconds;
const NANOS: usize = L::ArrayTimestamp_m_nanoseconds;
const _: () = assert!(ARRAY_BASE == 8);
const _: () = assert!(L::ArrayTimestamp_SIZE == 0x168);
const _: () = assert!(L::ArrayIntNull_SIZE == L::Array_SIZE + 8);
const _: () = assert!(L::ArrayInteger_SIZE == L::Array_SIZE + 8);

const NOT_FOUND: usize = usize::MAX;
const NPOS: usize = usize::MAX;

/// `realm::Timestamp` — `{int64_t m_seconds; int32_t m_nanoseconds; bool
/// m_is_null}`, 16 bytes, passed in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: i32,
    pub is_null: bool,
}
const _: () = assert!(core::mem::size_of::<Timestamp>() == L::Timestamp_SIZE);
const _: () = assert!(L::Timestamp_m_seconds == 0);
const _: () = assert!(L::Timestamp_m_nanoseconds == 8);
const _: () = assert!(L::Timestamp_m_is_null == 12);

extern "C" {
    #[link_name = "_ZTVN5realm14ArrayTimestampE"]
    static ARRAY_TIMESTAMP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm12ArrayIntNullE"]
    static ARRAY_INT_NULL_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm12ArrayIntegerE"]
    static ARRAY_INTEGER_VTABLE: [*const u8; 0];

    /// `size_t ArrayIntNull::find_first_in_range(int64_t, int64_t, size_t, size_t) const`
    #[link_name = "_ZNK5realm12ArrayIntNull19find_first_in_rangeEllmm"]
    fn int_null_find_first_in_range(this: *const u8, from: i64, to: i64, start: usize, end: usize) -> usize;
}

extern "C-unwind" {
    /// `static MemRef ArrayIntNull::create_array(Type, bool, size_t, Allocator&)`
    #[link_name = "_ZN5realm12ArrayIntNull12create_arrayENS_10NodeHeader4TypeEbmRNS_9AllocatorE"]
    fn int_null_create_array(r#type: i32, context_flag: bool, size: usize, alloc: *const u8) -> MemRef;
    /// `void ArrayIntNull::init_from_parent()`
    #[link_name = "_ZN5realm12ArrayIntNull16init_from_parentEv"]
    fn int_null_init_from_parent(this: *mut u8);
    /// `void ArrayIntNull::avoid_null_collision(int64_t)`
    #[link_name = "_ZN5realm12ArrayIntNull20avoid_null_collisionEl"]
    fn int_null_avoid_null_collision(this: *mut u8, value: i64);
}

#[inline]
unsafe fn arr(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(ARRAY_BASE))
}
#[inline]
unsafe fn seconds(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(SECONDS))
}
#[inline]
unsafe fn nanos(this: *mut u8) -> ArrayPtr {
    ArrayPtr(this.add(NANOS))
}

// ---- ArrayIntNull inline mirrors (seconds column) ----

/// `ArrayIntNull::null_value()` = `Array::get(0)`.
#[inline]
unsafe fn null_value(s: ArrayPtr) -> i64 {
    s.get(0)
}

/// `ArrayIntNull::get(ndx)` — `None` when the stored value equals the sentinel.
#[inline]
unsafe fn int_null_get(s: ArrayPtr, ndx: usize) -> Option<i64> {
    let v = s.get(ndx + 1);
    if v == null_value(s) {
        None
    } else {
        Some(v)
    }
}

/// `ArrayIntNull::size()` = `Array::size() - 1`.
#[inline]
unsafe fn int_null_size(s: ArrayPtr) -> usize {
    s.size().wrapping_sub(1)
}

#[derive(Clone, Copy)]
enum Cond {
    Equal,
    NotEqual,
    GreaterEqual,
    LessEqual,
}

/// `query_conditions.hpp` `operator()(v1, v2, v1null, v2null)` for the four
/// conditions the seconds column is searched with.
#[inline]
fn cond_matches(c: Cond, v1: i64, v2: i64, v1null: bool, v2null: bool) -> bool {
    match c {
        Cond::Equal => (v1null && v2null) || (!v1null && !v2null && v1 == v2),
        Cond::NotEqual => {
            if !v1null && !v2null {
                v1 != v2
            } else {
                !(v1null && v2null)
            }
        }
        Cond::GreaterEqual => (v1null && v2null) || (!v1null && !v2null && v1 >= v2),
        Cond::LessEqual => (v1null && v2null) || (!v1null && !v2null && v1 <= v2),
    }
}

/// `ArrayIntNull::find_first<cond>(std::optional<int64_t>, start, end)`
/// (`array_integer_tpl.hpp`), with `find_impl` inlined. The `end - start == 1`
/// shortcut and the `Equal` fall-back to a raw `ArrayWithFind` search for the
/// sentinel both select the same index as this scan: a non-null search value
/// equal to the sentinel can match no element, and the sentinel matches exactly
/// the null slots. `QueryStateFindFirst` with `baseindex2 = size_t(-1)` reports
/// `i - 1`.
unsafe fn int_null_find_first(s: ArrayPtr, c: Cond, value: Option<i64>, start: usize, end: usize) -> usize {
    let nv = null_value(s);
    let find_null = value.is_none();
    let v2 = value.unwrap_or(nv);
    let end2 = (if end == NPOS { int_null_size(s) } else { end }).wrapping_add(1);
    let mut i = start.wrapping_add(1);
    while i < end2 {
        let v = s.get(i);
        if cond_matches(c, v, v2, v == nv, find_null) {
            return i - 1;
        }
        i += 1;
    }
    NOT_FOUND
}

/// `ArrayIntNull::set(ndx, some(v))` (inline).
#[inline]
unsafe fn int_null_set_value(s: ArrayPtr, ndx: usize, v: i64) {
    int_null_avoid_null_collision(s.0, v);
    s.set(ndx + 1, v);
}

// ---- exported ----

/// `ArrayTimestamp::ArrayTimestamp(Allocator&)`. The inline base/member
/// constructors set the vptrs (address points measured by the layout probe
/// from a constructed object; they match the oracle constructor's relocations), `m_alloc`, and zero the rest; `set_parent(this, 0/1)` points
/// both columns at this object's `ArrayParent`. Fields the C++ leaves
/// indeterminate (`m_ref`, bounds) are zero here.
#[export_name = "_ZN5realm14ArrayTimestampC2ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_base(this: *mut u8, alloc: *const u8) {
    core::ptr::write_bytes(this, 0, L::ArrayTimestamp_SIZE);
    let w = |off: usize, p: *const u8| *(this.add(off) as *mut *const u8) = p;
    let ats = (&raw const ARRAY_TIMESTAMP_VTABLE).cast::<u8>();
    let ain = (&raw const ARRAY_INT_NULL_VTABLE).cast::<u8>();
    let ai = (&raw const ARRAY_INTEGER_VTABLE).cast::<u8>();
    // ArrayTimestamp: ArrayPayload group, Array (Node) group, ArrayParent group.
    w(0, ats.add(L::ArrayTimestamp_VT_PAYLOAD));
    w(ARRAY_BASE, ats.add(L::ArrayTimestamp_VT_NODE));
    w(ARRAY_BASE + L::Array_ARRAYPARENT_BASE, ats.add(L::ArrayTimestamp_VT_PARENT));
    w(ARRAY_BASE + L::Array_m_alloc, alloc);
    // Members: Node group, ArrayParent group, ArrayPayload group.
    let members = [
        (SECONDS, ain, L::ArrayIntNull_VT_NODE, L::ArrayIntNull_VT_PARENT, L::ArrayIntNull_VT_PAYLOAD),
        (NANOS, ai, L::ArrayInteger_VT_NODE, L::ArrayInteger_VT_PARENT, L::ArrayInteger_VT_PAYLOAD),
    ];
    for (base, vt, node, parent_ap, payload) in members {
        w(base, vt.add(node));
        w(base + L::Array_ARRAYPARENT_BASE, vt.add(parent_ap));
        w(base + L::Array_SIZE, vt.add(payload));
        w(base + L::Array_m_alloc, alloc);
    }
    let parent = arr(this).as_array_parent();
    seconds(this).set_parent(parent, 0);
    nanos(this).set_parent(parent, 1);
}

/// Complete-object constructor; identical (no virtual bases).
#[export_name = "_ZN5realm14ArrayTimestampC1ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_complete(this: *mut u8, alloc: *const u8) {
    ctor_base(this, alloc)
}

/// `void ArrayTimestamp::create()`
#[export_name = "_ZN5realm14ArrayTimestamp6createEv"]
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    let a = arr(this);
    let alloc = a.alloc_ptr();
    // Array::create(type_HasRefs, false, 2) → create_array(..., size 2, value 0)
    let mem = create_static(L::NodeHeader_type_HasRefs, false, L::NodeHeader_wtype_Bits, 2, 0, alloc);
    a.init_from_mem(mem);

    let secs = int_null_create_array(L::NodeHeader_type_Normal, false, 0, alloc);
    a.set_as_ref(0, secs.r#ref);
    // ArrayInteger::create_empty_array(type_Normal, false, alloc) (inline)
    let ns = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, alloc);
    a.set_as_ref(1, ns.r#ref);

    int_null_init_from_parent(seconds(this).0);
    nanos(this).init_from_parent();
}

/// `void ArrayTimestamp::init_from_mem(MemRef) noexcept`
#[export_name = "_ZN5realm14ArrayTimestamp13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    arr(this).init_from_mem(mem);
    int_null_init_from_parent(seconds(this).0);
    nanos(this).init_from_parent();
}

/// `void ArrayTimestamp::set(size_t, Timestamp)`
#[export_name = "_ZN5realm14ArrayTimestamp3setEmNS_9TimestampE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: Timestamp) {
    let s = seconds(this);
    if value.is_null {
        // set_null: the nanoseconds slot is left as it was.
        s.set(ndx + 1, null_value(s));
        return;
    }
    int_null_set_value(s, ndx, value.seconds);
    nanos(this).set(ndx, value.nanoseconds as i64);
}

/// `void ArrayTimestamp::insert(size_t, Timestamp)`
#[export_name = "_ZN5realm14ArrayTimestamp6insertEmNS_9TimestampE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: Timestamp) {
    let s = seconds(this);
    if value.is_null {
        s.insert(ndx + 1, null_value(s));
        nanos(this).insert(ndx, 0);
    } else {
        int_null_avoid_null_collision(s.0, value.seconds);
        s.insert(ndx + 1, value.seconds);
        nanos(this).insert(ndx, value.nanoseconds as i64);
    }
}

/// `int32_t(m_nanoseconds.get(ndx))`
#[inline]
unsafe fn nanos_at(this: *mut u8, ndx: usize) -> i32 {
    nanos(this).get(ndx) as i32
}

/// Shared body of `find_first<Greater/Less/GreaterEqual/LessEqual>` for a
/// non-null value: find a candidate by seconds with `<=`/`>=`, accept on a
/// strict seconds win, otherwise compare nanoseconds.
unsafe fn find_ordered(
    this: *mut u8,
    value: Timestamp,
    mut begin: usize,
    end: usize,
    sec_cond: Cond,
    strict_sec: fn(i64, i64) -> bool,
    nano_ok: fn(i32, i32) -> bool,
) -> usize {
    let s = seconds(this);
    let sec = value.seconds;
    while begin < end {
        let ret = int_null_find_first(s, sec_cond, Some(sec), begin, end);
        if ret == NOT_FOUND {
            return NOT_FOUND;
        }
        // Non-null: the seconds condition never matches a null against a value.
        let secs = s.get(ret + 1);
        if strict_sec(secs, sec) {
            return ret;
        }
        if nano_ok(nanos_at(this, ret), value.nanoseconds) {
            return ret;
        }
        begin = ret + 1;
    }
    NOT_FOUND
}

/// `find_first<Greater>`
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_7GreaterEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_greater(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    if value.is_null {
        return NOT_FOUND;
    }
    find_ordered(this, value, begin, end, Cond::GreaterEqual, |a, b| a > b, |a, b| a > b)
}

/// `find_first<Less>`
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_4LessEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_less(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    if value.is_null {
        return NOT_FOUND;
    }
    find_ordered(this, value, begin, end, Cond::LessEqual, |a, b| a < b, |a, b| a < b)
}

/// `find_first<GreaterEqual>`
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_12GreaterEqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_greater_equal(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    if value.is_null {
        return int_null_find_first(seconds(this), Cond::Equal, None, begin, end);
    }
    find_ordered(this, value, begin, end, Cond::GreaterEqual, |a, b| a > b, |a, b| a >= b)
}

/// `find_first<LessEqual>`
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_9LessEqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_less_equal(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    if value.is_null {
        return int_null_find_first(seconds(this), Cond::Equal, None, begin, end);
    }
    find_ordered(this, value, begin, end, Cond::LessEqual, |a, b| a < b, |a, b| a <= b)
}

/// `find_first<Equal>`. The non-null path calls the out-of-line
/// `ArrayIntNull::find_first(value, begin, end)`, which is `find_first<Equal>`.
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_5EqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_equal(this: *mut u8, value: Timestamp, mut begin: usize, end: usize) -> usize {
    let s = seconds(this);
    if value.is_null {
        return int_null_find_first(s, Cond::Equal, None, begin, end);
    }
    while begin < end {
        let res = int_null_find_first(s, Cond::Equal, Some(value.seconds), begin, end);
        if res == NPOS {
            return NOT_FOUND;
        }
        // int64 == int32 promoted: no truncation of the stored value.
        if nanos(this).get(res) == value.nanoseconds as i64 {
            return res;
        }
        begin = res + 1;
    }
    NOT_FOUND
}

/// `find_first<NotEqual>`
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_8NotEqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_not_equal(this: *mut u8, value: Timestamp, mut begin: usize, end: usize) -> usize {
    let s = seconds(this);
    if value.is_null {
        return int_null_find_first(s, Cond::NotEqual, None, begin, end);
    }
    let sec = value.seconds;
    while begin < end {
        match int_null_get(s, begin) {
            Some(v) if v == sec => {}
            _ => return begin,
        }
        if nanos_at(this, begin) != value.nanoseconds {
            return begin;
        }
        begin += 1;
    }
    NOT_FOUND
}

/// `size_t ArrayTimestamp::find_first_in_range(Timestamp from, Timestamp to,
/// size_t start, size_t end) const`
#[export_name = "_ZNK5realm14ArrayTimestamp19find_first_in_rangeENS_9TimestampES1_mm"]
pub unsafe extern "C" fn find_first_in_range(
    this: *mut u8,
    from: Timestamp,
    to: Timestamp,
    mut start: usize,
    end: usize,
) -> usize {
    let s = seconds(this);
    while start < end {
        start = int_null_find_first_in_range(s.0, from.seconds, to.seconds, start, end);
        if start != NOT_FOUND {
            // find_first_in_range only returns non-null slots; `*seconds` reads
            // the stored value.
            let secs = s.get(start + 1);
            let ns = nanos_at(this, start);
            if (from.seconds < secs || from.nanoseconds <= ns) && (to.seconds > secs || ns <= to.nanoseconds) {
                return start;
            }
            start += 1;
        }
    }
    NOT_FOUND
}

/// `void ArrayTimestamp::verify() const` — empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm14ArrayTimestamp6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}
