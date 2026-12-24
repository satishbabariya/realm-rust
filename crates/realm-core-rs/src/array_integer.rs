//! Port of `upstream/src/realm/array_integer.cpp`.
//!
//! `ArrayInteger` and `ArrayIntNull` are both `: public Array, public
//! ArrayPayload` (120 bytes; the ArrayPayload vptr sits at 112, after Array's
//! fields). `ArrayInteger` adds nothing to the format. `ArrayIntNull` does: slot
//! 0 holds the value that stands for null, and the elements live in slots 1...
//!
//! Format decisions in this unit:
//! - `create_array` makes `size + 1` zeros, so a new leaf's null is 0.
//! - `avoid_null_collision`: before a value is stored, if it falls outside
//!   the current width's `[lbound, ubound)`, the null becomes the upper bound of
//!   the width the value needs. If the value *is* that bound, the null moves up
//!   one more width step. Every stored null is then rewritten
//!   (`replace_nulls_with`), which widens the array. At width 64 the null is
//!   "random" (derived from a stack address) — upstream nondeterminism that
//!   traces must avoid (nullable ints >= 2^31; see JOURNAL).
//!
//! The query paths (`find*`, `get_chunk`) do not write, but they are this
//! object's sole definitions, so they are here too.

use crate::abi::array::{create_static, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_blobs_big::integer_column_add;

/// Offset of the `ArrayPayload` subobject (after Array's 112 bytes).
const PAYLOAD_BASE: usize = 112;
const _: () = assert!(PAYLOAD_BASE == L::Array_SIZE);
const _: () = assert!(L::ArrayInteger_SIZE == 120 && L::ArrayIntNull_SIZE == 120);
const _: () = assert!(L::QueryStateFindFirst_SIZE == 64);

const NPOS: usize = usize::MAX;

/// `type_Int` (0) + 1, the `Mixed::m_type` of an int.
const MIXED_TYPE_INT: u32 = 1;

/// `enum { cond_Equal, cond_NotEqual, cond_Greater, cond_Less,
/// cond_VTABLE_FINDER_COUNT, cond_None, cond_LeftNotNull }`
const COND_EQUAL: i32 = 0;
const COND_NOT_EQUAL: i32 = 1;
const COND_GREATER: i32 = 2;
const COND_LESS: i32 = 3;
const COND_NONE: i32 = 5;
const COND_LEFT_NOT_NULL: i32 = 6;

/// `std::optional<int64_t>` — 16 bytes, trivially copyable, two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptI64 {
    pub value: i64,
    pub engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptI64>() == 16);

impl OptI64 {
    #[inline]
    fn none() -> OptI64 {
        OptI64 { value: 0, engaged: false }
    }
    #[inline]
    fn some(v: i64) -> OptI64 {
        OptI64 { value: v, engaged: true }
    }
}

extern "C" {
    /// `static size_t Array::bit_width(int64_t)`
    #[link_name = "_ZN5realm5Array9bit_widthEl"]
    fn array_bit_width(v: i64) -> usize;
    /// `bool ArrayWithFind::find<Equal>(int64_t, size_t, size_t, size_t,
    /// QueryStateBase*) const` (template instance array_with_find.o emits)
    #[link_name = "_ZNK5realm13ArrayWithFind4findINS_5EqualEEEblmmmPNS_14QueryStateBaseE"]
    fn array_with_find_equal(awf: *const *const u8, value: i64, start: usize, end: usize, baseindex: usize, state: *mut u8)
        -> bool;
    /// `size_t Array::find_first(int64_t, size_t begin, size_t end) const`
    #[link_name = "_ZNK5realm5Array10find_firstElmm"]
    fn array_find_first(this: *const u8, value: i64, begin: usize, end: usize) -> usize;
    #[link_name = "_ZTVN5realm19QueryStateFindFirstE"]
    static QUERY_STATE_FIND_FIRST_VTABLE: [*const u8; 0];
}

/// `Array::get_chunk(size_t, int64_t[8]) const noexcept` (inline):
/// `(this->*(m_vtable->chunk_getter))(ndx, res)`. `VTable` is
/// `{Getter, ChunkGetter, Setter, Finder[4]}` of pointers-to-member-function
/// (`{ptr, this_adj}`, 16 bytes each); the getters are non-virtual.
unsafe fn array_get_chunk(this: *const u8, ndx: usize, res: *mut i64) {
    const CHUNK_GETTER: usize = 16;
    let vt = *(this.add(L::Array_m_vtable) as *const *const u8);
    let ptr = *(vt.add(CHUNK_GETTER) as *const usize);
    let adj = *(vt.add(CHUNK_GETTER + 8) as *const isize);
    let obj = this.offset(adj);
    let f: unsafe extern "C" fn(*const u8, usize, *mut i64) = if ptr & 1 != 0 {
        let vptr = *(obj as *const *const u8);
        core::mem::transmute(*(vptr.add(ptr - 1) as *const *const u8))
    } else {
        core::mem::transmute(ptr)
    };
    f(obj, ndx, res)
}

#[inline]
unsafe fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut())
}
#[inline]
unsafe fn lbound(this: *const u8) -> i64 {
    *(this.add(L::Array_m_lbound) as *const i64)
}
#[inline]
unsafe fn ubound(this: *const u8) -> i64 {
    *(this.add(L::Array_m_ubound) as *const i64)
}

/// `constexpr Array::ubound_for_width(size_t)`
fn ubound_for_width(width: usize) -> i64 {
    match width {
        32 => 0x7FFF_FFFF,
        16 => 0x7FFF,
        0 => 0,
        1 => 1,
        2 => 3,
        4 => 15,
        8 => 0x7F,
        64 => 0x7FFF_FFFF_FFFF_FFFF,
        _ => unreachable_width(),
    }
}

fn unreachable_width() -> i64 {
    extern "C" {
        fn abort() -> !;
    }
    unsafe { abort() } // REALM_UNREACHABLE
}

#[inline]
unsafe fn write_mixed_int(ret: *mut u8, v: i64) {
    ret.add(L::Mixed_m_type).cast::<u32>().write(MIXED_TYPE_INT);
    ret.add(L::Mixed_int_val).cast::<i64>().write(v);
}

// --- ArrayInteger -------------------------------------------------------------------

/// `Mixed ArrayInteger::get_any(size_t) const override` → `Mixed(get(ndx))`
#[export_name = "_ZNK5realm12ArrayInteger7get_anyEm"]
pub unsafe extern "C" fn int_get_any(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
    write_mixed_int(ret, arr(this).get(ndx));
    ret
}
#[export_name = "_ZThn112_NK5realm12ArrayInteger7get_anyEm"]
pub unsafe extern "C" fn int_get_any_thunk(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
    int_get_any(ret, this.sub(PAYLOAD_BASE), ndx)
}

/// `size_t ArrayInteger::find_first_in_range(int64_t, int64_t, size_t, size_t) const`
#[export_name = "_ZNK5realm12ArrayInteger19find_first_in_rangeEllmm"]
pub unsafe extern "C" fn int_find_first_in_range(this: *const u8, from: i64, to: i64, mut start: usize, end: usize) -> usize {
    if ubound(this) >= from && lbound(this) <= to {
        while start < end {
            let val = arr(this).get(start);
            if from <= val && val <= to {
                return start;
            }
            start += 1;
        }
    }
    NPOS
}

/// `void ArrayInteger::init_from_ref(ref_type) noexcept override` →
/// `Array::init_from_ref(ref)` (inline; only this object emits it).
#[export_name = "_ZN5realm12ArrayInteger13init_from_refEm"]
pub unsafe extern "C" fn int_init_from_ref(this: *mut u8, r#ref: usize) {
    arr(this).init_from_ref(r#ref);
}
#[export_name = "_ZThn112_N5realm12ArrayInteger13init_from_refEm"]
pub unsafe extern "C" fn int_init_from_ref_thunk(this: *mut u8, r#ref: usize) {
    int_init_from_ref(this.sub(PAYLOAD_BASE), r#ref);
}

// --- ArrayIntNull -------------------------------------------------------------------

#[inline]
unsafe fn null_value(this: *const u8) -> i64 {
    arr(this).get(0)
}
#[inline]
unsafe fn null_size(this: *const u8) -> usize {
    arr(this).size() - 1
}
#[inline]
unsafe fn null_get(this: *const u8, ndx: usize) -> OptI64 {
    let value = arr(this).get(ndx + 1);
    if value == null_value(this) {
        OptI64::none()
    } else {
        OptI64::some(value)
    }
}

/// `void ArrayIntNull::add(value_type)` (inline)
unsafe fn null_add(this: *mut u8, value: OptI64) {
    if value.engaged {
        avoid_null_collision(this, value.value);
        arr(this).add(value.value);
    } else {
        arr(this).add(null_value(this));
    }
}

/// `static MemRef ArrayIntNull::create_array(Type, bool, size_t, Allocator&)`:
/// the null value (0) goes first.
#[export_name = "_ZN5realm12ArrayIntNull12create_arrayENS_10NodeHeader4TypeEbmRNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn create_array(r#type: i32, context_flag: u32, size: usize, alloc: *const u8) -> MemRef {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let context_flag: bool = context_flag as u8 != 0;
    create_static(r#type, context_flag, L::NodeHeader_wtype_Bits, size + 1, 0, alloc) // Throws
}

/// `void ArrayIntNull::init_from_mem(MemRef) noexcept` → `Array::init_from_mem`
#[export_name = "_ZN5realm12ArrayIntNull13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    arr(this).init_from_mem(mem);
}

/// `void ArrayIntNull::init_from_ref(ref_type) noexcept override`
#[export_name = "_ZN5realm12ArrayIntNull13init_from_refEm"]
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    let header = translate(arr(this).alloc_ptr(), r#ref);
    init_from_mem(this, MemRef { addr: header, r#ref });
}
#[export_name = "_ZThn112_N5realm12ArrayIntNull13init_from_refEm"]
pub unsafe extern "C" fn init_from_ref_thunk(this: *mut u8, r#ref: usize) {
    init_from_ref(this.sub(PAYLOAD_BASE), r#ref);
}

/// `void ArrayIntNull::init_from_parent() noexcept`
#[export_name = "_ZN5realm12ArrayIntNull16init_from_parentEv"]
pub unsafe extern "C" fn init_from_parent(this: *mut u8) {
    init_from_ref(this, arr(this).get_ref_from_parent());
}

/// `next_null_candidate`: step by a prime (0xfffffffb), wrapping.
#[inline]
fn next_null_candidate(previous: i64) -> i64 {
    (previous as u64).wrapping_add(0xffff_fffb) as i64
}

/// `int_fast64_t ArrayIntNull::choose_random_null(int64_t incoming) const`.
/// Seeded from the address of a local, exactly as upstream (nondeterministic).
#[export_name = "_ZNK5realm12ArrayIntNull18choose_random_nullEl"]
pub unsafe extern "C" fn choose_random_null(this: *const u8, incoming: i64) -> i64 {
    let mut candidate: i64 = 0;
    candidate = core::ptr::addr_of!(candidate) as i64;
    loop {
        candidate = next_null_candidate(candidate);
        if candidate == incoming {
            continue;
        }
        if can_use_as_null(this, candidate) {
            return candidate;
        }
    }
}

/// `bool ArrayIntNull::can_use_as_null(int64_t) const` → `find_first(candidate) == npos`
#[export_name = "_ZNK5realm12ArrayIntNull15can_use_as_nullEl"]
pub unsafe extern "C" fn can_use_as_null(this: *const u8, candidate: i64) -> bool {
    find_first(this, OptI64::some(candidate), 0, NPOS) == NPOS
}

/// `void ArrayIntNull::replace_nulls_with(int64_t)`
#[export_name = "_ZN5realm12ArrayIntNull18replace_nulls_withEl"]
pub unsafe extern "C-unwind" fn replace_nulls_with(this: *mut u8, new_null: i64) {
    let a = arr(this);
    let old_null = null_value(this);
    a.set(0, new_null);
    let mut i = 1;
    loop {
        let found = array_find_first(this, old_null, i, NPOS);
        if found < a.size() {
            a.set(found, new_null);
            i = found + 1;
        } else {
            break;
        }
    }
}

/// `void ArrayIntNull::avoid_null_collision(int64_t)`
#[export_name = "_ZN5realm12ArrayIntNull20avoid_null_collisionEl"]
pub unsafe extern "C-unwind" fn avoid_null_collision(this: *mut u8, value: i64) {
    if arr(this).width() == 64 {
        if value == null_value(this) {
            let new_null = choose_random_null(this, value);
            replace_nulls_with(this, new_null);
        }
    } else if value < lbound(this) || value >= ubound(this) {
        let mut new_width = array_bit_width(value);
        let mut new_upper_bound = ubound_for_width(new_width);

        // The upper bound is the magic NULL value; if the incoming value is
        // exactly it, upgrade one step further.
        if new_width < 64 && value == new_upper_bound {
            new_width = if new_width == 0 { 1 } else { new_width * 2 };
            new_upper_bound = ubound_for_width(new_width);
        }

        let new_null = if new_width == 64 {
            // Width will be upgraded to 64, so we need to pick a random NULL.
            choose_random_null(this, value)
        } else {
            new_upper_bound
        };

        replace_nulls_with(this, new_null); // Expands array
    }
}

/// `void ArrayIntNull::find_all(IntegerColumn*, value_type, size_t col_offset,
/// size_t begin, size_t end) const`
#[export_name = "_ZNK5realm12ArrayIntNull8find_allEPNS_13IntegerColumnESt8optionalIlEmmm"]
pub unsafe extern "C-unwind" fn find_all(
    this: *const u8,
    result: *mut u8,
    value: OptI64,
    col_offset: usize,
    begin: usize,
    mut end: usize,
) {
    if end == NPOS {
        end = null_size(this);
    }
    for i in begin..end {
        let v = null_get(this, i);
        // optional == optional: both empty, or both engaged and equal
        let eq = v.engaged == value.engaged && (!v.engaged || v.value == value.value);
        if eq {
            integer_column_add(result, (col_offset + i) as i64);
        }
    }
}

/// A `QueryStateBase` subclass object (only `match(size_t)` is called here).
#[inline]
unsafe fn state_match(state: *mut u8, index: usize) -> bool {
    let vptr = *(state as *const *const u8);
    let f: unsafe extern "C" fn(*mut u8, usize) -> bool =
        core::mem::transmute(*(vptr.add(L::QueryStateBase_match_VSLOT) as *const *const u8));
    f(state, index)
}

/// `ArrayIntNull::find_impl<cond>(value_type, size_t, size_t, QueryStateBase*)`
unsafe fn find_impl(this: *const u8, cond: i32, opt_value: OptI64, start: usize, end: usize, state: *mut u8) -> bool {
    let null = arr(this).get(0);
    let find_null = !opt_value.engaged;
    let end2 = (if end == NPOS { null_size(this) } else { end }) + 1;
    let start2 = start + 1;
    let baseindex2 = usize::MAX;

    if cond == COND_EQUAL {
        let value = if find_null {
            null
        } else if opt_value.value == null {
            // The value equals the null value: it cannot be in the array.
            return true;
        } else {
            opt_value.value
        };
        // Fall back to plain Array find.
        let awf: *const u8 = this; // ArrayWithFind { const Array& m_array }
        return array_with_find_equal(&awf, value, start2, end2, baseindex2, state);
    }

    let value = if opt_value.engaged { opt_value.value } else { null };
    for i in start2..end2 {
        let v = arr(this).get(i);
        let v_null = v == null;
        let hit = match cond {
            COND_NOT_EQUAL => {
                if !v_null && !find_null {
                    v != value
                } else {
                    !(v_null && find_null)
                }
            }
            COND_GREATER => !(v_null || find_null) && v > value,
            COND_LESS => !(v_null || find_null) && v < value,
            COND_NONE => true,
            COND_LEFT_NOT_NULL => !v_null,
            _ => false,
        };
        if hit && !state_match(state, i.wrapping_add(baseindex2)) {
            return false; // tell caller to stop aggregating/search
        }
    }
    true
}

/// `bool ArrayIntNull::find(int cond, value_type, size_t, size_t, QueryStateBase*) const`
#[export_name = "_ZNK5realm12ArrayIntNull4findEiSt8optionalIlEmmPNS_14QueryStateBaseE"]
pub unsafe extern "C" fn find(this: *const u8, cond: i32, value: OptI64, start: usize, end: usize, state: *mut u8) -> bool {
    match cond {
        COND_EQUAL | COND_NOT_EQUAL | COND_GREATER | COND_LESS | COND_NONE | COND_LEFT_NOT_NULL => {
            find_impl(this, cond, value, start, end, state)
        }
        _ => false,
    }
}

/// `QueryStateFindFirst state;` on the Rust stack.
#[repr(C, align(8))]
struct FindFirstState([u8; L::QueryStateFindFirst_SIZE]);

impl FindFirstState {
    unsafe fn new() -> Self {
        let mut s = FindFirstState([0; L::QueryStateFindFirst_SIZE]);
        let p = s.0.as_mut_ptr();
        let vt = (&raw const QUERY_STATE_FIND_FIRST_VTABLE).cast::<u8>();
        *(p as *mut *const u8) = vt.add(L::QueryStateFindFirst_VT);
        *(p.add(L::QueryStateFindFirst_m_minmax_key) as *mut i64) = -1;
        *(p.add(L::QueryStateFindFirst_m_limit) as *mut usize) = 1;
        *(p.add(L::QueryStateFindFirst_m_state) as *mut usize) = NPOS;
        s
    }
}

/// `size_t ArrayIntNull::find_first(value_type, size_t begin, size_t end) const`
/// → `find_first<Equal>`
#[export_name = "_ZNK5realm12ArrayIntNull10find_firstESt8optionalIlEmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: OptI64, start: usize, end: usize) -> usize {
    if end.wrapping_sub(start) == 1 {
        let opt_int = null_get(this, start);
        let v1null = !opt_int.engaged;
        let v2null = !value.engaged;
        let hit = (v1null && v2null) || (!v1null && !v2null && opt_int.value == value.value);
        return if hit { start } else { NPOS };
    }
    let mut state = FindFirstState::new();
    let p = state.0.as_mut_ptr();
    find_impl(this, COND_EQUAL, value, start, end, p);
    *(p.add(L::QueryStateFindFirst_m_state) as *const usize)
}

/// `size_t ArrayIntNull::find_first_in_range(int64_t, int64_t, size_t, size_t) const`
#[export_name = "_ZNK5realm12ArrayIntNull19find_first_in_rangeEllmm"]
pub unsafe extern "C" fn find_first_in_range(this: *const u8, from: i64, to: i64, start: usize, end: usize) -> usize {
    if ubound(this) >= from && lbound(this) <= to {
        for i in start..end {
            let val = null_get(this, i);
            if val.engaged && val.value >= from && val.value <= to {
                return i;
            }
        }
    }
    NPOS
}

/// `void ArrayIntNull::get_chunk(size_t, value_type res[8]) const noexcept`
#[export_name = "_ZNK5realm12ArrayIntNull9get_chunkEmPSt8optionalIlE"]
pub unsafe extern "C" fn get_chunk(this: *const u8, ndx: usize, res: *mut OptI64) {
    let mut tmp = [0i64; 8];
    array_get_chunk(this, ndx + 1, tmp.as_mut_ptr());
    let null = null_value(this);
    for (i, t) in tmp.iter().enumerate() {
        let r = res.add(i);
        if *t == null {
            // assignment from a disengaged optional: only the flag changes
            (*r).engaged = false;
        } else {
            *r = OptI64::some(*t);
        }
    }
}

/// `Mixed ArrayIntNull::get_any(size_t) const override` → `Mixed(get(ndx))`
#[export_name = "_ZNK5realm12ArrayIntNull7get_anyEm"]
pub unsafe extern "C" fn get_any(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
    let v = null_get(this, ndx);
    if v.engaged {
        write_mixed_int(ret, v.value);
    } else {
        ret.add(L::Mixed_m_type).cast::<u32>().write(0);
    }
    ret
}
#[export_name = "_ZThn112_NK5realm12ArrayIntNull7get_anyEm"]
pub unsafe extern "C" fn get_any_thunk(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
    get_any(ret, this.sub(PAYLOAD_BASE), ndx)
}

/// `void ArrayIntNull::move(ArrayIntNull& dst, size_t ndx)`
#[export_name = "_ZN5realm12ArrayIntNull4moveERS0_m"]
pub unsafe extern "C-unwind" fn r#move(this: *mut u8, dst: *mut u8, ndx: usize) {
    let sz = null_size(this);
    for i in ndx..sz {
        null_add(dst, null_get(this, i));
    }
    arr(this).truncate(ndx + 1);
}

// --- ArrayInteger RTTI, vtable, destructors ------------------------------------------

pub mod rtti {
    use super::PAYLOAD_BASE;
    use crate::abi::layout as L;

    #[repr(transparent)]
    pub struct Slot(*const u8);
    unsafe impl Sync for Slot {}

    extern "C" {
        #[link_name = "_ZdlPvm"]
        fn operator_delete_sized(p: *mut u8, size: usize);
        #[link_name = "_ZN5realm12ArrayPayloadD2Ev"]
        fn array_payload_d2(this: *mut u8);
        #[link_name = "_ZTVN10__cxxabiv121__vmi_class_type_infoE"]
        static VMI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTIN5realm5ArrayE"]
        static TYPEINFO_ARRAY: u8;
        #[link_name = "_ZTIN5realm12ArrayPayloadE"]
        static TYPEINFO_ARRAY_PAYLOAD: u8;
        #[link_name = "_ZNK5realm4Node13calc_byte_lenEmm"]
        fn node_calc_byte_len_();
        #[link_name = "_ZNK5realm4Node15calc_item_countEmm"]
        fn node_calc_item_count_();
        #[link_name = "_ZN5realm5Array16update_child_refEmm"]
        fn array_update_child_ref_();
        #[link_name = "_ZNK5realm5Array13get_child_refEm"]
        fn array_get_child_ref_();
        #[link_name = "_ZThn56_NK5realm5Array13get_child_refEm"]
        fn thunk56_get_child_ref_();
        #[link_name = "_ZThn56_N5realm5Array16update_child_refEmm"]
        fn thunk56_update_child_ref_();
        #[link_name = "_ZN5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm"]
        fn set_parent_();
        #[link_name = "_ZThn112_N5realm12ArrayInteger10set_parentEPNS_11ArrayParentEm"]
        fn thunk112_set_parent_();
        #[link_name = "_ZNK5realm12ArrayPayload9need_specEv"]
        fn need_spec_();
        #[link_name = "_ZNK5realm12ArrayPayload8set_specEPNS_4SpecEm"]
        fn set_spec_();
    }

    const fn fp(f: unsafe extern "C" fn()) -> Slot {
        Slot(f as *const u8)
    }
    const fn word(v: i64) -> Slot {
        Slot(v as usize as *const u8)
    }

    /// `~ArrayInteger()`: store the three vptrs of ArrayInteger, then
    /// `~ArrayPayload` on the payload subobject (what GCC emitted).
    #[export_name = "_ZN5realm12ArrayIntegerD2Ev"]
    pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
        let vt = VTABLE.as_ptr().cast::<u8>();
        *(this as *mut *const u8) = vt.wrapping_add(L::ArrayInteger_VT_NODE);
        *(this.add(L::Array_ARRAYPARENT_BASE) as *mut *const u8) = vt.wrapping_add(L::ArrayInteger_VT_PARENT);
        *(this.add(PAYLOAD_BASE) as *mut *const u8) = vt.wrapping_add(L::ArrayInteger_VT_PAYLOAD);
        array_payload_d2(this.add(PAYLOAD_BASE));
    }
    #[export_name = "_ZN5realm12ArrayIntegerD1Ev"]
    pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
        dtor_d2(this);
    }
    #[export_name = "_ZN5realm12ArrayIntegerD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        dtor_d2(this);
        operator_delete_sized(this, L::ArrayInteger_SIZE);
    }
    #[export_name = "_ZThn56_N5realm12ArrayIntegerD1Ev"]
    pub unsafe extern "C" fn thunk56_d1(this: *mut u8) {
        dtor_d1(this.sub(L::Array_ARRAYPARENT_BASE));
    }
    #[export_name = "_ZThn56_N5realm12ArrayIntegerD0Ev"]
    pub unsafe extern "C" fn thunk56_d0(this: *mut u8) {
        dtor_d0(this.sub(L::Array_ARRAYPARENT_BASE));
    }
    #[export_name = "_ZThn112_N5realm12ArrayIntegerD1Ev"]
    pub unsafe extern "C" fn thunk112_d1(this: *mut u8) {
        dtor_d1(this.sub(PAYLOAD_BASE));
    }
    #[export_name = "_ZThn112_N5realm12ArrayIntegerD0Ev"]
    pub unsafe extern "C" fn thunk112_d0(this: *mut u8) {
        dtor_d0(this.sub(PAYLOAD_BASE));
    }

    #[export_name = "_ZTSN5realm12ArrayIntegerE"]
    pub static TYPEINFO_NAME: [u8; 23] = *b"N5realm12ArrayIntegerE\0";

    /// `__vmi_class_type_info`: flags 0, 2 bases — Array public at 0 (0x2),
    /// ArrayPayload public at 112 (`112 << 8 | 0x2`).
    #[export_name = "_ZTIN5realm12ArrayIntegerE"]
    pub static TYPEINFO: [Slot; 7] = [
        Slot((&raw const VMI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TYPEINFO_NAME.as_ptr()),
        word(2 << 32), // __flags = 0, __base_count = 2
        Slot(&raw const TYPEINFO_ARRAY),
        word(0x2),
        Slot(&raw const TYPEINFO_ARRAY_PAYLOAD),
        word(((PAYLOAD_BASE as i64) << 8) | 0x2),
    ];

    #[export_name = "_ZTVN5realm12ArrayIntegerE"]
    pub static VTABLE: [Slot; 26] = [
        // primary: ArrayInteger / Array / Node
        word(0),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(dtor_d1 as *const u8),
        Slot(dtor_d0 as *const u8),
        fp(node_calc_byte_len_),
        fp(node_calc_item_count_),
        fp(array_update_child_ref_),
        fp(array_get_child_ref_),
        Slot(super::int_init_from_ref as *const u8),
        fp(set_parent_),
        Slot(super::int_get_any as *const u8),
        // ArrayParent in Array, at 56
        word(-(L::Array_ARRAYPARENT_BASE as i64)),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(thunk56_d1 as *const u8),
        Slot(thunk56_d0 as *const u8),
        fp(thunk56_get_child_ref_),
        fp(thunk56_update_child_ref_),
        // ArrayPayload, at 112
        word(-(PAYLOAD_BASE as i64)),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(thunk112_d1 as *const u8),
        Slot(thunk112_d0 as *const u8),
        Slot(super::int_init_from_ref_thunk as *const u8),
        fp(thunk112_set_parent_),
        Slot(super::int_get_any_thunk as *const u8),
        fp(need_spec_),
        fp(set_spec_),
    ];
    const _: () = assert!(
        L::ArrayInteger_VT_NODE == 16 && L::ArrayInteger_VT_PARENT == 104 && L::ArrayInteger_VT_PAYLOAD == 152
    );
}
