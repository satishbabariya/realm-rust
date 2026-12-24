//! Port of `upstream/src/realm/array_string.cpp`.
//!
//! `ArrayString : public ArrayPayload` is the leaf accessor for string columns.
//! It owns one of four leaf formats, placement-constructed in `m_storage`:
//!
//! | `m_type` | leaf | header |
//! |---|---|---|
//! | 0 small_strings  | `ArrayStringShort` (fixed-width blocks) | no refs, `wtype_Multiply` |
//! | 1 medium_strings | `ArraySmallBlobs` (offsets + blob + nulls) | has refs, context flag clear |
//! | 2 big_strings    | `ArrayBigBlobs` (one blob per value) | has refs, context flag set |
//! | 3 enum_strings   | `Array` of indexes into the column's enum keys | no refs, not Multiply |
//!
//! Leaves only upgrade: small → medium when a value is 16..=63 bytes, and
//! small or medium → big when it is longer. An upgrade copies every value in
//! order into a new node, frees the old node, and re-points the parent. The
//! thresholds, the copy order and the free order all reach the file.
//!
//! ## Layout (measured): 512 bytes
//! `ArrayPayload` vptr at 0, `m_type` at 8, `m_alloc` at 16, `m_storage` at 24
//! (448 bytes), `m_arr` at 472, `m_spec` at 480, `m_col_ndx` at 488,
//! `m_nullable` at 496, `m_string_enum_values` (`unique_ptr<ArrayString>`) at 504.

use crate::cxx::operator_new;
use crate::abi::array::{construct_array_at, destroy_deep_ref, translate, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_binary::{bb, construct_big, construct_small, sb};
use crate::array_blob::BinaryData;
use crate::array_blobs_big as big;
use crate::array_blobs_small as small;
use crate::array_string_short::{self as short, StringData};

const _: () = assert!(L::ArrayString_SIZE == 0x200 && L::ArrayString_m_string_enum_values == 0x1f8);
const _: () = assert!(L::ArrayString_m_storage + L::ArraySmallBlobs_SIZE <= L::ArrayString_m_arr);

const SMALL: u32 = 0;
const MEDIUM: u32 = 1;
const BIG: u32 = 2;
const ENUM: u32 = 3;

/// `small_string_max_size` (ArrayStringShort) and `medium_string_max_size`.
const SMALL_STRING_MAX_SIZE: usize = 15;
const MEDIUM_STRING_MAX_SIZE: usize = 63;

/// `type_String` (2) + 1, the `Mixed::m_type` of a non-null string.
const MIXED_TYPE_STRING: u32 = 3;

/// Primary-vtable byte offsets (address point = D1).
const VOFF_D0: usize = 8;
const VOFF_INIT_FROM_REF: usize = 16;
const VOFF_SET_PARENT: usize = 24;

const NPOS: usize = usize::MAX;

extern "C" {
    /// `ref_type Spec::get_enumkeys_ref(size_t, ArrayParent*&) noexcept`
    #[link_name = "_ZN5realm4Spec16get_enumkeys_refEmRPNS_11ArrayParentE"]
    fn spec_get_enumkeys_ref(spec: *mut u8, column_ndx: usize, keys_parent: *mut *mut u8) -> usize;
    #[link_name = "_ZTVN5realm5ArrayE"]
    static ARRAY_VTABLE: [*const u8; 0];
    fn abort() -> !;
}

// --- fields -------------------------------------------------------------------

#[inline]
unsafe fn ty(this: *const u8) -> u32 {
    *(this.add(L::ArrayString_m_type) as *const u32)
}
#[inline]
unsafe fn set_ty(this: *mut u8, t: u32) {
    *(this.add(L::ArrayString_m_type) as *mut u32) = t;
}
#[inline]
unsafe fn alloc_of(this: *const u8) -> *const u8 {
    *(this.add(L::ArrayString_m_alloc) as *const *const u8)
}
#[inline]
unsafe fn arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(*(this.add(L::ArrayString_m_arr) as *const *mut u8))
}
#[inline]
unsafe fn storage(this: *mut u8) -> *mut u8 {
    this.add(L::ArrayString_m_storage)
}
#[inline]
unsafe fn set_arr(this: *mut u8, p: *mut u8) {
    *(this.add(L::ArrayString_m_arr) as *mut *mut u8) = p;
}
#[inline]
unsafe fn nullable(this: *const u8) -> bool {
    *this.add(L::ArrayString_m_nullable) != 0
}
#[inline]
unsafe fn enum_values(this: *const u8) -> *mut u8 {
    *(this.add(L::ArrayString_m_string_enum_values) as *const *mut u8)
}

#[inline]
fn as_binary(v: StringData) -> BinaryData {
    BinaryData { data: v.data, size: v.size }
}

/// `BinaryData` → `StringData` without the zero terminator (`get_string`).
#[inline]
fn bin_to_string(bin: BinaryData) -> StringData {
    if bin.data.is_null() {
        StringData::NULL
    } else {
        StringData { data: bin.data, size: bin.size - 1 }
    }
}

/// `operator<(StringData, StringData)`: nulls first, then `memcmp` on the
/// common prefix, then the shorter one.
unsafe fn string_less(a: StringData, b: StringData) -> bool {
    if a.is_null() || b.is_null() {
        return (!a.is_null() as u8) < (!b.is_null() as u8);
    }
    let n = a.size.min(b.size);
    let sa = if n == 0 { &[][..] } else { core::slice::from_raw_parts(a.data, n) };
    let sb_ = if n == 0 { &[][..] } else { core::slice::from_raw_parts(b.data, n) };
    let cmp = sa.cmp(sb_);
    if cmp == core::cmp::Ordering::Equal && a.size < b.size {
        return true;
    }
    cmp == core::cmp::Ordering::Less
}

// --- placement constructors -------------------------------------------------------

/// `new (p) ArrayStringShort(alloc, nullable)`
unsafe fn construct_short(p: *mut u8, alloc: *const u8, nullable: bool) {
    let vt = (&raw const short::rtti::VTABLE).cast::<u8>();
    construct_array_at(p, vt.add(L::ArrayStringShort_VT_NODE), vt.add(L::ArrayStringShort_VT_PARENT), alloc);
    *p.add(L::ArrayStringShort_m_nullable) = nullable as u8;
}

/// `new (p) Array(alloc)`
unsafe fn construct_plain(p: *mut u8, alloc: *const u8) {
    let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
    construct_array_at(p, vt.add(L::Array_VT_NODE), vt.add(L::Array_VT_PARENT), alloc);
}

/// `ArrayStringShort::create()` → `create_array(0, alloc)` =
/// `Array::create(type_Normal, false, wtype_Multiply, 0, 0, alloc)`, then attach.
unsafe fn short_create(a: ArrayPtr) {
    let mem = crate::abi::array::create_static(
        L::NodeHeader_type_Normal,
        false,
        L::NodeHeader_wtype_Multiply,
        0,
        0,
        a.alloc_ptr(),
    ); // Throws
    a.init_from_mem(mem);
}

// --- per-format string helpers (inline in C++) ------------------------------------

#[inline]
unsafe fn medium_get_string(a: ArrayPtr, ndx: usize) -> StringData {
    bin_to_string(sb::get(a, ndx))
}
#[inline]
unsafe fn big_get_string(a: ArrayPtr, ndx: usize) -> StringData {
    bin_to_string(bb::get(a, ndx))
}

// --- exported -----------------------------------------------------------------------

/// `ArrayString::ArrayString(Allocator&)`
#[export_name = "_ZN5realm11ArrayStringC2ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_c2(this: *mut u8, alloc: *const u8) {
    let vt = (&raw const rtti::VTABLE).cast::<u8>();
    *(this as *mut *const u8) = vt.add(L::ArrayString_VT_PAYLOAD);
    set_ty(this, SMALL);
    *(this.add(L::ArrayString_m_alloc) as *mut *const u8) = alloc;
    *(this.add(L::ArrayString_m_spec) as *mut *mut u8) = core::ptr::null_mut();
    *(this.add(L::ArrayString_m_col_ndx) as *mut usize) = NPOS;
    *this.add(L::ArrayString_m_nullable) = 1;
    *(this.add(L::ArrayString_m_string_enum_values) as *mut *mut u8) = core::ptr::null_mut();
    let s = storage(this);
    construct_short(s, alloc, true);
    set_arr(this, s);
}
#[export_name = "_ZN5realm11ArrayStringC1ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_c1(this: *mut u8, alloc: *const u8) {
    ctor_c2(this, alloc)
}

/// `void ArrayString::create()`
#[export_name = "_ZN5realm11ArrayString6createEv"]
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    short_create(arr(this));
}

/// `void ArrayString::init_from_mem(MemRef) noexcept`
#[export_name = "_ZN5realm11ArrayString13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    let header = mem.addr;
    let parent = arr(this).parent();
    let ndx_in_parent = arr(this).ndx_in_parent();
    let alloc = alloc_of(this);
    let s = storage(this);

    let long_strings = crate::abi::array::get_hasrefs_from_header(header);
    if !long_strings {
        // Small strings
        let is_small = ((*header.add(4) & 0x18) >> 3) as i32 == L::NodeHeader_wtype_Multiply;
        if is_small {
            construct_short(s, alloc, nullable(this));
            ArrayPtr(s).init_from_mem(mem);
            set_ty(this, SMALL);
        } else {
            construct_plain(s, alloc);
            ArrayPtr(s).init_from_mem(mem);
            // m_string_enum_values = std::make_unique<ArrayString>(m_alloc);
            let fresh = operator_new(L::ArrayString_SIZE);
            ctor_c2(fresh, alloc);
            let old = enum_values(this);
            *(this.add(L::ArrayString_m_string_enum_values) as *mut *mut u8) = fresh;
            if !old.is_null() {
                vcall_d0(old);
            }
            let mut p: *mut u8 = core::ptr::null_mut();
            let spec = *(this.add(L::ArrayString_m_spec) as *const *mut u8);
            let col_ndx = *(this.add(L::ArrayString_m_col_ndx) as *const usize);
            let r = spec_get_enumkeys_ref(spec, col_ndx, &mut p);
            vcall_init_from_ref(fresh, r);
            vcall_set_parent(fresh, p, col_ndx);
            set_ty(this, ENUM);
        }
    } else {
        let is_big = (*header.add(4) & 0x20) != 0;
        if !is_big {
            construct_small(s, alloc);
            small::init_from_mem(s, mem);
            set_ty(this, MEDIUM);
        } else {
            construct_big(s, alloc, nullable(this));
            ArrayPtr(s).init_from_mem(mem);
            set_ty(this, BIG);
        }
    }
    arr(this).set_parent(parent, ndx_in_parent);
}

#[inline]
unsafe fn vslot(obj: *const u8, off: usize) -> *const u8 {
    let vptr = *(obj as *const *const u8);
    *(vptr.add(off) as *const *const u8)
}
unsafe fn vcall_d0(obj: *mut u8) {
    let f: unsafe extern "C" fn(*mut u8) = core::mem::transmute(vslot(obj, VOFF_D0));
    f(obj)
}
unsafe fn vcall_init_from_ref(obj: *mut u8, r: usize) {
    let f: unsafe extern "C" fn(*mut u8, usize) = core::mem::transmute(vslot(obj, VOFF_INIT_FROM_REF));
    f(obj, r)
}
unsafe fn vcall_set_parent(obj: *mut u8, parent: *mut u8, ndx: usize) {
    let f: unsafe extern "C" fn(*mut u8, *mut u8, usize) = core::mem::transmute(vslot(obj, VOFF_SET_PARENT));
    f(obj, parent, ndx)
}

/// `void ArrayString::init_from_ref(ref_type) noexcept override` (inline; this
/// object's weak copy is the only one).
#[export_name = "_ZN5realm11ArrayString13init_from_refEm"]
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    init_from_mem(this, MemRef { addr: translate(alloc_of(this), r#ref), r#ref });
}

/// `void ArrayString::init_from_parent()` — `init_from_ref` is a virtual call.
#[export_name = "_ZN5realm11ArrayString16init_from_parentEv"]
pub unsafe extern "C" fn init_from_parent(this: *mut u8) {
    let r = arr(this).get_ref_from_parent();
    vcall_init_from_ref(this, r);
}

/// `void ArrayString::destroy() noexcept`
#[export_name = "_ZN5realm11ArrayString7destroyEv"]
pub unsafe extern "C" fn destroy(this: *mut u8) {
    let a = arr(this);
    if a.is_attached() {
        destroy_deep_ref(a.r#ref(), alloc_of(this));
        detach(this);
    }
}

/// `void ArrayString::detach() noexcept`: back to the just-constructed state.
#[export_name = "_ZN5realm11ArrayString6detachEv"]
pub unsafe extern "C" fn detach(this: *mut u8) {
    arr(this).detach();
    let s = storage(this);
    construct_short(s, alloc_of(this), true);
    set_arr(this, s);
    set_ty(this, SMALL);
}

/// `size_t ArrayString::size() const`
#[export_name = "_ZNK5realm11ArrayString4sizeEv"]
pub unsafe extern "C" fn size(this: *const u8) -> usize {
    match ty(this) {
        MEDIUM => sb::size(arr(this)),
        SMALL | BIG | ENUM => arr(this).size(),
        _ => 0,
    }
}

/// `void ArrayString::add(StringData)`
#[export_name = "_ZN5realm11ArrayString3addENS_10StringDataE"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: StringData) {
    match upgrade_leaf(this, value.size) {
        SMALL => {
            let a = arr(this);
            short::insert(a.0, a.size(), value);
        }
        MEDIUM => small::add(arr(this).0, as_binary(value), (true) as u32),
        BIG => big::add(arr(this).0, value.data, value.size, (true) as u32),
        ENUM => {
            let a = arr(this);
            let ndx = a.size();
            a.add(0);
            set(this, ndx, value);
        }
        _ => {}
    }
}

/// `void ArrayString::set(size_t, StringData)`
#[export_name = "_ZN5realm11ArrayString3setEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: StringData) {
    match upgrade_leaf(this, value.size) {
        SMALL => short::set(arr(this).0, ndx, value),
        MEDIUM => small::set(arr(this).0, ndx, as_binary(value), (true) as u32),
        BIG => big::set(arr(this).0, ndx, value.data, value.size, (true) as u32),
        ENUM => {
            let ev = enum_values(this);
            let sz = size(ev);
            let mut res = find_first(ev, value, 0, sz);
            if res == NPOS {
                add(ev, value);
                res = sz;
            }
            arr(this).set(ndx, res as i64);
        }
        _ => {}
    }
}

/// `void ArrayString::insert(size_t, StringData)`
#[export_name = "_ZN5realm11ArrayString6insertEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: StringData) {
    match upgrade_leaf(this, value.size) {
        SMALL => short::insert(arr(this).0, ndx, value),
        MEDIUM => small::insert(arr(this).0, ndx, as_binary(value), (true) as u32),
        BIG => big::insert(arr(this).0, ndx, value.data, value.size, (true) as u32),
        ENUM => {
            arr(this).insert(ndx, 0);
            set(this, ndx, value);
        }
        _ => {}
    }
}

/// `StringData ArrayString::get(size_t) const`
#[export_name = "_ZNK5realm11ArrayString3getEm"]
pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> StringData {
    match ty(this) {
        SMALL => short::get(arr(this).0, ndx),
        MEDIUM => medium_get_string(arr(this), ndx),
        BIG => big_get_string(arr(this), ndx),
        ENUM => {
            let index = arr(this).get(ndx) as usize;
            get(enum_values(this), index)
        }
        _ => StringData::NULL,
    }
}

/// `StringData ArrayString::get_legacy(size_t) const`
#[export_name = "_ZNK5realm11ArrayString10get_legacyEm"]
pub unsafe extern "C" fn get_legacy(this: *const u8, ndx: usize) -> StringData {
    match ty(this) {
        MEDIUM => {
            let s = small::get_string_legacy(arr(this).0, ndx);
            StringData { data: s.data, size: s.size }
        }
        _ => get(this, ndx),
    }
}

/// `Mixed ArrayString::get_any(size_t) const override` → `Mixed(get(ndx))`,
/// returned through `sret`. A null sets only `m_type = 0`.
#[export_name = "_ZNK5realm11ArrayString7get_anyEm"]
pub unsafe extern "C" fn get_any(ret: *mut u8, this: *const u8, ndx: usize) -> *mut u8 {
    let v = get(this, ndx);
    if !v.is_null() {
        ret.add(L::Mixed_m_type).cast::<u32>().write(MIXED_TYPE_STRING);
        ret.add(L::Mixed_string_val).cast::<StringData>().write(v);
    } else {
        ret.add(L::Mixed_m_type).cast::<u32>().write(0);
    }
    ret
}

/// `bool ArrayString::is_null(size_t) const`
#[export_name = "_ZNK5realm11ArrayString7is_nullEm"]
pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
    match ty(this) {
        SMALL => short::is_null(arr(this).0, ndx),
        MEDIUM => sb::is_null(arr(this), ndx),
        BIG => bb::is_null(arr(this), ndx),
        ENUM => {
            let index = arr(this).get(ndx) as usize;
            is_null(enum_values(this), index)
        }
        _ => false,
    }
}

/// `void ArrayString::erase(size_t)`
#[export_name = "_ZN5realm11ArrayString5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    match ty(this) {
        SMALL => short::erase(arr(this).0, ndx),
        MEDIUM => small::erase(arr(this).0, ndx),
        BIG => bb::erase(arr(this), ndx),
        ENUM => arr(this).erase(ndx),
        _ => {}
    }
}

/// `void ArrayString::move(ArrayString& dst, size_t ndx)`
#[export_name = "_ZN5realm11ArrayString4moveERS0_m"]
pub unsafe extern "C-unwind" fn r#move(this: *mut u8, dst: *mut u8, ndx: usize) {
    let sz = size(this);
    for i in ndx..sz {
        add(dst, get(this, i));
    }
    match ty(this) {
        SMALL => arr(this).truncate(ndx),
        MEDIUM => sb::truncate(arr(this), ndx),
        BIG => arr(this).truncate_and_destroy_children(ndx),
        ENUM => abort(), // REALM_UNREACHABLE
        _ => {}
    }
}

/// `void ArrayString::clear()`
#[export_name = "_ZN5realm11ArrayString5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    match ty(this) {
        SMALL | ENUM => arr(this).truncate(0),
        MEDIUM => sb::clear(arr(this)),
        BIG => arr(this).truncate_and_destroy_children(0),
        _ => {}
    }
}

/// `size_t ArrayString::find_first(StringData, size_t, size_t) const noexcept`
#[export_name = "_ZNK5realm11ArrayString10find_firstENS_10StringDataEmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: StringData, begin: usize, end: usize) -> usize {
    match ty(this) {
        SMALL => short::find_first(arr(this).0, value, begin, end),
        MEDIUM => small::find_first(arr(this).0, as_binary(value), (true) as u32, begin, end),
        BIG => big::find_first(arr(this).0, value.data, value.size, (true) as u32, begin, end),
        ENUM => {
            let ev = enum_values(this);
            let sz = size(ev);
            let res = find_first(ev, value, 0, sz);
            if res != NPOS {
                return arr(this).find_first(res as i64, begin, end);
            }
            NPOS
        }
        _ => NPOS,
    }
}

/// `lower_bound_string<T>`: binary search with `operator<` on StringData.
unsafe fn lower_bound_string(n: usize, get_string: impl Fn(usize) -> StringData, value: StringData) -> usize {
    let mut i = 0;
    let mut sz = n;
    while 0 < sz {
        let half = sz / 2;
        let mid = i + half;
        let probe = get_string(mid);
        if string_less(probe, value) {
            i = mid + 1;
            sz -= half + 1;
        } else {
            sz = half;
        }
    }
    i
}

/// `size_t ArrayString::lower_bound(StringData)`
#[export_name = "_ZN5realm11ArrayString11lower_boundENS_10StringDataE"]
pub unsafe extern "C" fn lower_bound(this: *mut u8, value: StringData) -> usize {
    let a = arr(this);
    match ty(this) {
        SMALL => lower_bound_string(a.size(), |i| short::get(a.0, i), value),
        MEDIUM => lower_bound_string(sb::size(a), |i| medium_get_string(a, i), value),
        BIG => lower_bound_string(a.size(), |i| big_get_string(a, i), value),
        _ => NPOS,
    }
}

/// `ArrayString::Type ArrayString::upgrade_leaf(size_t value_size)`
#[export_name = "_ZN5realm11ArrayString12upgrade_leafEm"]
pub unsafe extern "C-unwind" fn upgrade_leaf(this: *mut u8, value_size: usize) -> u32 {
    let t = ty(this);
    if t == BIG {
        return BIG;
    }
    if t == ENUM {
        return ENUM;
    }
    let alloc = alloc_of(this);
    let s = storage(this);

    if t == MEDIUM {
        if value_size <= MEDIUM_STRING_MAX_SIZE {
            return MEDIUM;
        }
        // Upgrade root leaf from medium to big strings
        let string_medium = arr(this);
        let mut buf = BigBuf([0; L::ArrayBigBlobs_SIZE]);
        let big_blobs = ArrayPtr(buf.0.as_mut_ptr());
        construct_big(big_blobs.0, alloc, true);
        bb::create(big_blobs); // Throws

        let n = sb::size(string_medium);
        for i in 0..n {
            let v = medium_get_string(string_medium, i);
            big::add(big_blobs.0, v.data, v.size, (true) as u32); // Throws
        }
        let parent = string_medium.parent();
        let ndx_in_parent = string_medium.ndx_in_parent();
        sb::destroy(string_medium);

        construct_big(s, alloc, true);
        replace_root(s, big_blobs.get_mem(), parent, ndx_in_parent);
        set_ty(this, BIG);
        return BIG;
    }

    // m_type == small
    if value_size <= SMALL_STRING_MAX_SIZE {
        return SMALL;
    }

    let string_short = arr(this);
    if value_size <= MEDIUM_STRING_MAX_SIZE {
        // Upgrade root leaf from small to medium strings
        let mut buf = SmallBuf([0; L::ArraySmallBlobs_SIZE]);
        let string_long = ArrayPtr(buf.0.as_mut_ptr());
        construct_small(string_long.0, alloc);
        sb::create(string_long); // Throws

        let n = string_short.size();
        for i in 0..n {
            small::add(string_long.0, as_binary(short::get(string_short.0, i)), (true) as u32); // Throws
        }
        let parent = string_short.parent();
        let ndx_in_parent = string_short.ndx_in_parent();
        string_short.destroy();

        construct_small(s, alloc);
        small::init_from_mem(s, string_long.get_mem());
        let a = ArrayPtr(s);
        a.set_parent(parent, ndx_in_parent);
        a.update_parent(); // Throws
        set_ty(this, MEDIUM);
    } else {
        // Upgrade root leaf from small to big strings
        let mut buf = BigBuf([0; L::ArrayBigBlobs_SIZE]);
        let big_blobs = ArrayPtr(buf.0.as_mut_ptr());
        construct_big(big_blobs.0, alloc, true);
        bb::create(big_blobs); // Throws

        let n = string_short.size();
        for i in 0..n {
            let v = short::get(string_short.0, i);
            big::add(big_blobs.0, v.data, v.size, (true) as u32); // Throws
        }
        let parent = string_short.parent();
        let ndx_in_parent = string_short.ndx_in_parent();
        string_short.destroy();

        construct_big(s, alloc, true);
        replace_root(s, big_blobs.get_mem(), parent, ndx_in_parent);
        set_ty(this, BIG);
    }
    ty(this)
}

#[repr(C, align(8))]
struct BigBuf([u8; L::ArrayBigBlobs_SIZE]);
#[repr(C, align(8))]
struct SmallBuf([u8; L::ArraySmallBlobs_SIZE]);

/// `arr->init_from_mem(mem); arr->set_parent(parent, ndx); arr->update_parent();`
/// for a freshly constructed ArrayBigBlobs.
unsafe fn replace_root(s: *mut u8, mem: MemRef, parent: *mut u8, ndx_in_parent: usize) {
    let a = ArrayPtr(s);
    a.init_from_mem(mem);
    a.set_parent(parent, ndx_in_parent);
    a.update_parent(); // Throws
}

/// `void ArrayString::verify() const` — empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm11ArrayString6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

// --- RTTI, vtable, destructors ------------------------------------------------------

pub mod rtti {
    use crate::abi::layout as L;

    #[repr(transparent)]
    pub struct Slot(*const u8);
    unsafe impl Sync for Slot {}

    extern "C" {
        #[link_name = "_ZdlPvm"]
        fn operator_delete_sized(p: *mut u8, size: usize);
        #[link_name = "_ZN5realm12ArrayPayloadD2Ev"]
        fn array_payload_d2(this: *mut u8);
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTIN5realm12ArrayPayloadE"]
        static TYPEINFO_ARRAY_PAYLOAD: u8;
        // Inline virtuals other objects also emit; only addresses go in the vtable.
        #[link_name = "_ZN5realm11ArrayString10set_parentEPNS_11ArrayParentEm"]
        fn set_parent_();
        #[link_name = "_ZNK5realm11ArrayString9need_specEv"]
        fn need_spec_();
        #[link_name = "_ZNK5realm11ArrayString8set_specEPNS_4SpecEm"]
        fn set_spec_();
    }

    const fn fp(f: unsafe extern "C" fn()) -> Slot {
        Slot(f as *const u8)
    }

    /// `~ArrayString()`: store ArrayString's primary vptr, destroy
    /// `m_string_enum_values` (virtual deleting destructor), then
    /// `~ArrayPayload` (what GCC emitted). Defined here as well as in the
    /// objects that emit weak copies, so this strong one is what links.
    #[export_name = "_ZN5realm11ArrayStringD2Ev"]
    pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
        *(this as *mut *const u8) = VTABLE.as_ptr().cast::<u8>().wrapping_add(L::ArrayString_VT_PAYLOAD);
        let ev = *(this.add(L::ArrayString_m_string_enum_values) as *const *mut u8);
        if !ev.is_null() {
            super::vcall_d0(ev);
        }
        array_payload_d2(this);
    }
    #[export_name = "_ZN5realm11ArrayStringD1Ev"]
    pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
        dtor_d2(this);
    }
    #[export_name = "_ZN5realm11ArrayStringD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        dtor_d2(this);
        operator_delete_sized(this, L::ArrayString_SIZE);
    }

    #[export_name = "_ZTSN5realm11ArrayStringE"]
    pub static TYPEINFO_NAME: [u8; 22] = *b"N5realm11ArrayStringE\0";

    #[export_name = "_ZTIN5realm11ArrayStringE"]
    pub static TYPEINFO: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TYPEINFO_NAME.as_ptr()),
        Slot(&raw const TYPEINFO_ARRAY_PAYLOAD),
    ];

    #[export_name = "_ZTVN5realm11ArrayStringE"]
    pub static VTABLE: [Slot; 9] = [
        Slot(core::ptr::null()),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(dtor_d1 as *const u8),
        Slot(dtor_d0 as *const u8),
        Slot(super::init_from_ref as *const u8),
        fp(set_parent_),
        Slot(super::get_any as *const u8),
        fp(need_spec_),
        fp(set_spec_),
    ];
    const _: () = assert!(L::ArrayString_VT_PAYLOAD == 0x10);
}
