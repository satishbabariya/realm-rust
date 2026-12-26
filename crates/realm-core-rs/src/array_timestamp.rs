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
//! instantiations that no other object references; they are not needed: every
//! search here compares element by element. The class's vtable has no key function
//! and is a COMDAT every user emits, so it is referenced, not defined.
//!
//! ## Layout (`layout.rs`, measured by the probe)
//!
//! `ArrayTimestamp : public ArrayPayload, private Array` — ArrayPayload vptr at 0,
//! `Array` at 8 (its ArrayParent at 0x40), `m_seconds` at 0x78, `m_nanoseconds`
//! at 0xf0; 0x168 bytes. Both members are `Array` + `ArrayPayload` (0x78 bytes)
//! with the `Array` at offset 0.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cmp::Ordering;

use crate::abi::array::{construct_array_at, create_static, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_integer::{
    avoid_null_collision as int_null_avoid_null_collision, create_array as int_null_create_array,
    init_from_parent as int_null_init_from_parent, NullableInts,
};
pub use crate::types::Timestamp;

const _: () = assert!(L::ArrayTimestamp_ARRAY_BASE == 8);
const _: () = assert!(L::ArrayTimestamp_SIZE == 0x168);
const _: () = assert!(L::ArrayIntNull_SIZE == L::Array_SIZE + 8);
const _: () = assert!(L::ArrayInteger_SIZE == L::Array_SIZE + 8);

const NPOS: usize = usize::MAX;

extern "C" {
    #[link_name = "_ZTVN5realm14ArrayTimestampE"]
    static ARRAY_TIMESTAMP_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm12ArrayIntNullE"]
    static ARRAY_INT_NULL_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm12ArrayIntegerE"]
    static ARRAY_INTEGER_VTABLE: [*const u8; 0];
}

/// The three arrays of a C++ `ArrayTimestamp`. It is **attached** when all three
/// are; both columns then have the same number of elements.
#[derive(Clone, Copy)]
struct Timestamps {
    root: ArrayPtr,
    seconds: NullableInts,
    nanos: ArrayPtr,
}

impl Timestamps {
    fn new(this: *mut u8) -> Self {
        let part = |offset| ArrayPtr(this.wrapping_add(offset));
        Timestamps {
            root: part(L::ArrayTimestamp_ARRAY_BASE),
            seconds: NullableInts(part(L::ArrayTimestamp_m_seconds)),
            nanos: part(L::ArrayTimestamp_m_nanoseconds),
        }
    }

    /// How element `ndx` compares with `value`, or `None` if it is null. The
    /// nanoseconds are read only if the seconds are equal.
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    unsafe fn cmp(self, ndx: usize, value: Timestamp) -> Option<Ordering> {
        // SAFETY: same contract.
        unsafe {
            let seconds = self.seconds.get(ndx)?;
            let nanos = || self.nanos.get(ndx).cmp(&i64::from(value.nanoseconds));
            Some(seconds.cmp(&value.seconds).then_with(nanos))
        }
    }

    /// The first element of `begin..end` whose order relative to `value` is
    /// accepted, or `NPOS`; `end` may be `NPOS` for the size. For a null `value`,
    /// `null_matches` gets whether each element is null.
    ///
    /// # Safety
    /// As for [`find_first_equal`].
    unsafe fn find(
        self,
        value: Timestamp,
        begin: usize,
        end: usize,
        accept: fn(Option<Ordering>) -> bool,
        null_matches: fn(bool) -> bool,
    ) -> usize {
        // SAFETY: every index is below the leaf's size.
        unsafe {
            let end = if end == NPOS { self.seconds.size() } else { end };
            let found = if value.is_null {
                (begin..end).find(|&i| null_matches(self.seconds.get(i).is_none()))
            } else {
                (begin..end).find(|&i| accept(self.cmp(i, value)))
            };
            found.unwrap_or(NPOS)
        }
    }
}

// ---- exported ----

/// `ArrayTimestamp::ArrayTimestamp(Allocator&)`. The inline base/member
/// constructors set the vptrs (address points measured by the layout probe
/// from a constructed object; they match the oracle constructor's relocations),
/// `m_alloc`, and zero the rest; `set_parent(this, 0/1)` points both columns at
/// this object's `ArrayParent`. Fields the C++ leaves indeterminate (`m_ref`,
/// bounds) are zero here.
///
/// # Safety
/// `this` must be writable for `ArrayTimestamp_SIZE` bytes and aligned to 8.
/// `alloc` must be a valid allocator for as long as the object is used.
#[export_name = "_ZN5realm14ArrayTimestampC2ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_base(this: *mut u8, alloc: *const u8) {
    let leaf = Timestamps::new(this);
    let ats = (&raw const ARRAY_TIMESTAMP_VTABLE).cast::<u8>();
    let ain = (&raw const ARRAY_INT_NULL_VTABLE).cast::<u8>();
    let ai = (&raw const ARRAY_INTEGER_VTABLE).cast::<u8>();
    let arrays = [
        (leaf.root, ats, L::ArrayTimestamp_VT_NODE, L::ArrayTimestamp_VT_PARENT),
        (leaf.seconds.0, ain, L::ArrayIntNull_VT_NODE, L::ArrayIntNull_VT_PARENT),
        (leaf.nanos, ai, L::ArrayInteger_VT_NODE, L::ArrayInteger_VT_PARENT),
    ];
    // The `ArrayPayload` subobject is first in this class and after the array in
    // its members.
    let payloads = [
        (this, ats, L::ArrayTimestamp_VT_PAYLOAD),
        (leaf.seconds.0 .0.wrapping_add(L::Array_SIZE), ain, L::ArrayIntNull_VT_PAYLOAD),
        (leaf.nanos.0.wrapping_add(L::Array_SIZE), ai, L::ArrayInteger_VT_PAYLOAD),
    ];
    // SAFETY: all subobjects are inside the object, and each gets the vtable of its
    // class. The parent is the object that the columns are in.
    unsafe {
        this.write_bytes(0, L::ArrayTimestamp_SIZE);
        for (a, vt, node, parent) in arrays {
            construct_array_at(a.0, vt.wrapping_add(node), vt.wrapping_add(parent), alloc);
        }
        for (p, vt, payload) in payloads {
            p.cast::<*const u8>().write(vt.wrapping_add(payload));
        }
        let parent = leaf.root.as_array_parent();
        leaf.seconds.0.set_parent(parent, 0);
        leaf.nanos.set_parent(parent, 1);
    }
}

/// Complete-object constructor; identical (no virtual bases).
///
/// # Safety
/// As for [`ctor_base`].
#[export_name = "_ZN5realm14ArrayTimestampC1ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_complete(this: *mut u8, alloc: *const u8) {
    // SAFETY: same contract.
    unsafe { ctor_base(this, alloc) }
}

/// `void ArrayTimestamp::create()`
///
/// # Safety
/// `this` must be a constructed `ArrayTimestamp`.
#[export_name = "_ZN5realm14ArrayTimestamp6createEv"]
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    let leaf = Timestamps::new(this);
    // SAFETY: the arrays have a valid allocator, and each new node is attached
    // before it is used. The order decides where each node is allocated.
    unsafe {
        let alloc = leaf.root.alloc_ptr();
        // Array::create(type_HasRefs, false, 2) → create_array(..., size 2, value 0)
        leaf.root.create_sized(L::NodeHeader_type_HasRefs, false, 2, 0); // Throws

        let seconds = int_null_create_array(L::NodeHeader_type_Normal, 0, 0, alloc); // Throws
        leaf.root.set_as_ref(0, seconds.r#ref);
        // ArrayInteger::create_empty_array(type_Normal, false, alloc) (inline)
        let nanos = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Bits, 0, 0, alloc); // Throws
        leaf.root.set_as_ref(1, nanos.r#ref);

        int_null_init_from_parent(leaf.seconds.0 .0);
        leaf.nanos.init_from_parent();
    }
}

/// `void ArrayTimestamp::init_from_mem(MemRef) noexcept`
///
/// # Safety
/// `this` must be a constructed `ArrayTimestamp`, and `mem` the root of a timestamp
/// leaf in its allocator.
#[export_name = "_ZN5realm14ArrayTimestamp13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    let leaf = Timestamps::new(this);
    // SAFETY: the root holds the refs of both columns.
    unsafe {
        leaf.root.init_from_mem(mem);
        int_null_init_from_parent(leaf.seconds.0 .0);
        leaf.nanos.init_from_parent();
    }
}

/// `void ArrayTimestamp::set(size_t, Timestamp)`
///
/// # Safety
/// `this` must be an attached `ArrayTimestamp` with a valid or null parent and more
/// than `ndx` elements.
#[export_name = "_ZN5realm14ArrayTimestamp3setEmNS_9TimestampE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: Timestamp) {
    let Timestamps { seconds, nanos, .. } = Timestamps::new(this);
    // SAFETY: same contract. A new null value is chosen before the seconds are
    // stored, so they cannot be read back as null.
    unsafe {
        if value.is_null {
            // set_null: the nanoseconds slot is left as it was.
            seconds.0.set(ndx + 1, seconds.null());
            return;
        }
        int_null_avoid_null_collision(seconds.0 .0, value.seconds);
        seconds.0.set(ndx + 1, value.seconds);
        nanos.set(ndx, i64::from(value.nanoseconds));
    }
}

/// `void ArrayTimestamp::insert(size_t, Timestamp)`
///
/// # Safety
/// As for [`set`], but the leaf must have at least `ndx` elements.
#[export_name = "_ZN5realm14ArrayTimestamp6insertEmNS_9TimestampE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: Timestamp) {
    let Timestamps { seconds, nanos, .. } = Timestamps::new(this);
    // SAFETY: as in `set`.
    unsafe {
        if value.is_null {
            seconds.0.insert(ndx + 1, seconds.null());
            nanos.insert(ndx, 0);
        } else {
            int_null_avoid_null_collision(seconds.0 .0, value.seconds);
            seconds.0.insert(ndx + 1, value.seconds);
            nanos.insert(ndx, i64::from(value.nanoseconds));
        }
    }
}

/// `find_first<Equal>`
///
/// # Safety
/// `this` must be an attached `ArrayTimestamp`. `end` must be `usize::MAX` or at
/// most its size.
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_5EqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_equal(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe { Timestamps::new(this).find(value, begin, end, |o| o == Some(Ordering::Equal), |null| null) }
}

/// `find_first<NotEqual>`
///
/// # Safety
/// As for [`find_first_equal`].
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_8NotEqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_not_equal(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe { Timestamps::new(this).find(value, begin, end, |o| o != Some(Ordering::Equal), |null| !null) }
}

/// `find_first<Greater>`
///
/// # Safety
/// As for [`find_first_equal`].
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_7GreaterEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_greater(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe { Timestamps::new(this).find(value, begin, end, |o| o.is_some_and(Ordering::is_gt), |_| false) }
}

/// `find_first<Less>`
///
/// # Safety
/// As for [`find_first_equal`].
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_4LessEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_less(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe { Timestamps::new(this).find(value, begin, end, |o| o.is_some_and(Ordering::is_lt), |_| false) }
}

/// `find_first<GreaterEqual>`
///
/// # Safety
/// As for [`find_first_equal`].
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_12GreaterEqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_greater_equal(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe { Timestamps::new(this).find(value, begin, end, |o| o.is_some_and(Ordering::is_ge), |null| null) }
}

/// `find_first<LessEqual>`
///
/// # Safety
/// As for [`find_first_equal`].
#[export_name = "_ZNK5realm14ArrayTimestamp10find_firstINS_9LessEqualEEEmNS_9TimestampEmm"]
pub unsafe extern "C" fn find_first_less_equal(this: *mut u8, value: Timestamp, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe { Timestamps::new(this).find(value, begin, end, |o| o.is_some_and(Ordering::is_le), |null| null) }
}

/// `size_t ArrayTimestamp::find_first_in_range(Timestamp from, Timestamp to,
/// size_t start, size_t end) const`. Nulls are never in range.
///
/// # Safety
/// `this` must be an attached `ArrayTimestamp` with at least `end` elements.
#[export_name = "_ZNK5realm14ArrayTimestamp19find_first_in_rangeENS_9TimestampES1_mm"]
pub unsafe extern "C" fn find_first_in_range(
    this: *mut u8,
    from: Timestamp,
    to: Timestamp,
    start: usize,
    end: usize,
) -> usize {
    let leaf = Timestamps::new(this);
    // SAFETY: every index is below the leaf's size.
    unsafe {
        let (lbound, ubound) = leaf.seconds.0.bounds();
        if ubound < from.seconds || lbound > to.seconds {
            return NPOS;
        }
        let in_range = |i| {
            leaf.cmp(i, from).is_some_and(Ordering::is_ge) && leaf.cmp(i, to).is_some_and(Ordering::is_le)
        };
        (start..end).find(|&i| in_range(i)).unwrap_or(NPOS)
    }
}

/// `void ArrayTimestamp::verify() const`: empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm14ArrayTimestamp6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}
