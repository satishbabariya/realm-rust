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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::mem::{offset_of, size_of, MaybeUninit};
use core::{ptr, slice};

use crate::abi::array::{
    construct_array_at, create_static, destroy_deep_ref, header_at, translate, vtable_fn, ArrayPtr, MemRef,
    ARRAY_VTABLE,
};
use crate::abi::layout as L;
use crate::array_blob::BinaryData;
use crate::array_blobs_big::{self as big, BigBlobs};
use crate::array_blobs_small::{self as small, SmallBlobs};
use crate::array_string_short::{self as short, StringData};
use crate::cxx::operator_new;
use crate::spec::get_enumkeys_ref as spec_get_enumkeys_ref;
use crate::types::Mixed;

// `ArrayString::Type`
const SMALL: u32 = 0;
const MEDIUM: u32 = 1;
const BIG: u32 = 2;
const ENUM: u32 = 3;

/// `small_string_max_size` (ArrayStringShort) and `medium_string_max_size`.
const SMALL_STRING_MAX_SIZE: usize = 15;
const MEDIUM_STRING_MAX_SIZE: usize = 63;

/// `type_String` (2) + 1, the `Mixed::m_type` of a non-null string.
const MIXED_TYPE_STRING: u32 = 3;

/// The `add_zero_term`/`is_string` argument of the blob leaves: strings are
/// stored with a terminator.
const ZERO_TERM: u32 = 1;

/// Byte offsets of the slots of the primary vtable (the first is D1).
const VSLOT_D0: usize = 8;
const VSLOT_INIT_FROM_REF: usize = 16;
const VSLOT_SET_PARENT: usize = 24;

const NPOS: usize = usize::MAX;

extern "C" {
    fn abort() -> !;
}

/// The C++ object.
///
/// Below, `this` is **constructed** when the constructor has run on it, and
/// **attached** when `create` or an `init_from_*` has also run. In both cases
/// `arr` points to `storage`, which holds a leaf accessor of the kind that
/// `r#type` says. For an enum leaf, `enum_values` is an attached `ArrayString`
/// that holds the column's distinct values. A changing function also needs a valid
/// or null parent.
#[repr(C)]
struct Repr {
    vptr: *const u8,
    r#type: u32,
    alloc: *const u8,
    storage: MaybeUninit<[u64; 56]>,
    arr: *mut u8,
    spec: *mut u8,
    col_ndx: usize,
    nullable: u8,
    enum_values: *mut u8,
}

const _: () = {
    assert!(size_of::<Repr>() == L::ArrayString_SIZE);
    assert!(offset_of!(Repr, r#type) == L::ArrayString_m_type);
    assert!(offset_of!(Repr, alloc) == L::ArrayString_m_alloc);
    assert!(offset_of!(Repr, storage) == L::ArrayString_m_storage);
    assert!(offset_of!(Repr, arr) == L::ArrayString_m_arr);
    assert!(offset_of!(Repr, spec) == L::ArrayString_m_spec);
    assert!(offset_of!(Repr, col_ndx) == L::ArrayString_m_col_ndx);
    assert!(offset_of!(Repr, nullable) == L::ArrayString_m_nullable);
    assert!(offset_of!(Repr, enum_values) == L::ArrayString_m_string_enum_values);
    let room = size_of::<[u64; 56]>();
    assert!(L::ArraySmallBlobs_SIZE <= room);
    assert!(L::ArrayBigBlobs_SIZE <= room);
    assert!(L::ArrayStringShort_SIZE <= room && L::Array_SIZE <= room);
};

/// The leaf accessor in `m_storage`.
#[derive(Clone, Copy)]
enum Leaf {
    /// `ArrayStringShort`
    Small(ArrayPtr),
    Medium(SmallBlobs),
    Big(BigBlobs),
    /// The indexes, and the `ArrayString` that holds the values.
    Enum(ArrayPtr, *mut u8),
}

impl Leaf {
    /// # Safety
    /// `this` must be constructed.
    unsafe fn of(this: *const u8) -> Leaf {
        let this = this.cast::<Repr>();
        // SAFETY: the constructor set these fields.
        let (arr, kind, enum_values) = unsafe { ((*this).arr, (*this).r#type, (*this).enum_values) };
        match kind {
            SMALL => Leaf::Small(ArrayPtr(arr)),
            MEDIUM => Leaf::Medium(SmallBlobs::new(arr)),
            BIG => Leaf::Big(BigBlobs::new(arr)),
            _ => Leaf::Enum(ArrayPtr(arr), enum_values),
        }
    }

    /// The leaf's root array.
    fn root(self) -> ArrayPtr {
        match self {
            Leaf::Small(a) | Leaf::Enum(a, _) => a,
            Leaf::Medium(leaf) => leaf.root,
            Leaf::Big(leaf) => leaf.0,
        }
    }
}

#[inline]
fn as_binary(v: StringData) -> BinaryData {
    BinaryData { data: v.data, size: v.size }
}

/// `BinaryData` → `StringData` without the zero terminator (`get_string`).
#[inline]
fn bin_to_string(bin: BinaryData) -> StringData {
    if bin.is_null() {
        StringData::NULL
    } else {
        StringData { data: bin.data, size: bin.size - 1 }
    }
}

/// The string's bytes, or `None` for null. Their order is that of
/// `operator<(StringData, StringData)`: null first, then `memcmp`, then the
/// shorter one.
///
/// # Safety
/// `v.data` must be null or readable for `v.size` bytes during `'a`.
unsafe fn bytes<'a>(v: StringData) -> Option<&'a [u8]> {
    // SAFETY: the pointer is not null; the rest is the caller's guarantee.
    (!v.is_null()).then(|| unsafe { slice::from_raw_parts(v.data, v.size) })
}

// --- placement constructors -------------------------------------------------------

/// `new (&m_storage) ArrayStringShort(alloc, nullable)`, over the old accessor.
/// The type is left for the caller to set.
///
/// # Safety
/// `this` must have its allocator set. The accessor in `m_storage` is gone after
/// this call.
unsafe fn construct_short(this: *mut Repr, nullable: bool) -> ArrayPtr {
    let vt = (&raw const short::rtti::VTABLE).cast::<u8>();
    let (node, parent) =
        (vt.wrapping_add(L::ArrayStringShort_VT_NODE), vt.wrapping_add(L::ArrayStringShort_VT_PARENT));
    // SAFETY: `storage` has room for the array and its flag and is aligned to 8.
    unsafe {
        let p = (&raw mut (*this).storage).cast::<u8>();
        construct_array_at(p, node, parent, (*this).alloc);
        *p.add(L::ArrayStringShort_m_nullable) = u8::from(nullable);
        ArrayPtr(p)
    }
}

/// `new (&m_storage) Array(alloc)`, over the old accessor.
///
/// # Safety
/// As for [`construct_short`].
unsafe fn construct_plain(this: *mut Repr) -> ArrayPtr {
    let vt = (&raw const ARRAY_VTABLE).cast::<u8>();
    // SAFETY: `storage` has room for the array and is aligned to 8.
    unsafe {
        let p = (&raw mut (*this).storage).cast::<u8>();
        construct_array_at(p, vt.wrapping_add(L::Array_VT_NODE), vt.wrapping_add(L::Array_VT_PARENT), (*this).alloc);
        ArrayPtr(p)
    }
}

/// `new (&m_storage) ArraySmallBlobs(alloc)`, over the old accessor.
///
/// # Safety
/// As for [`construct_short`].
unsafe fn construct_medium(this: *mut Repr) -> SmallBlobs {
    // SAFETY: `storage` has room for the leaf and is aligned to 8.
    unsafe { SmallBlobs::construct_at((&raw mut (*this).storage).cast(), (*this).alloc) }
}

/// `new (&m_storage) ArrayBigBlobs(alloc, nullable)`, over the old accessor.
///
/// # Safety
/// As for [`construct_short`].
unsafe fn construct_big(this: *mut Repr, nullable: bool) -> BigBlobs {
    // SAFETY: `storage` has room for the leaf and is aligned to 8.
    unsafe { BigBlobs::construct_at((&raw mut (*this).storage).cast(), (*this).alloc, nullable) }
}

// --- exported -----------------------------------------------------------------------

/// `ArrayString::ArrayString(Allocator&)`
///
/// # Safety
/// `this` must be writable for `ArrayString_SIZE` bytes and aligned to 8. `alloc`
/// must be a valid allocator for as long as the object is used.
#[export_name = "_ZN5realm11ArrayStringC2ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_c2(this: *mut u8, alloc: *const u8) {
    let vt = (&raw const rtti::VTABLE).cast::<u8>();
    let repr = this.cast::<Repr>();
    // SAFETY: the caller guarantees the memory; the allocator is set before the
    // leaf accessor needs it.
    unsafe {
        (*repr).vptr = vt.wrapping_add(L::ArrayString_VT_PAYLOAD);
        (*repr).r#type = SMALL;
        (*repr).alloc = alloc;
        (*repr).spec = ptr::null_mut();
        (*repr).col_ndx = NPOS;
        (*repr).nullable = 1;
        (*repr).enum_values = ptr::null_mut();
        (*repr).arr = construct_short(repr, true).0;
    }
}

/// The complete-object constructor.
///
/// # Safety
/// As for [`ctor_c2`].
#[export_name = "_ZN5realm11ArrayStringC1ERNS_9AllocatorE"]
pub unsafe extern "C" fn ctor_c1(this: *mut u8, alloc: *const u8) {
    // SAFETY: same contract.
    unsafe { ctor_c2(this, alloc) }
}

/// `void ArrayString::create()` → `ArrayStringShort::create()`: an empty leaf
/// whose width counts bytes.
///
/// # Safety
/// `this` must be constructed and not yet attached.
#[export_name = "_ZN5realm11ArrayString6createEv"]
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    // SAFETY: the array's allocator is valid, and `create_static` returns a new
    // node in it.
    unsafe {
        let a = Leaf::of(this).root();
        let alloc = a.alloc_ptr();
        let mem = create_static(L::NodeHeader_type_Normal, false, L::NodeHeader_wtype_Multiply, 0, 0, alloc); // Throws
        a.init_from_mem(mem);
    }
}

/// `void ArrayString::init_from_mem(MemRef) noexcept`
///
/// # Safety
/// `this` must be constructed. `mem` must be the root of a string leaf in its
/// allocator. If the leaf is an enum leaf, the spec and column must be set.
#[export_name = "_ZN5realm11ArrayString13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    let repr = this.cast::<Repr>();
    // SAFETY: the header says which kind of leaf `mem` is. The parent is read
    // before the accessor that holds it is overwritten.
    unsafe {
        let old = Leaf::of(this).root();
        let (parent, ndx_in_parent) = (old.parent(), old.ndx_in_parent());
        let nullable = (*repr).nullable != 0;
        let header = header_at(mem.addr);

        let (kind, root) = if header.has_refs() {
            if header.context_flag() {
                let leaf = construct_big(repr, nullable);
                leaf.0.init_from_mem(mem);
                (BIG, leaf.0)
            } else {
                let leaf = construct_medium(repr);
                small::init_from_mem(leaf.root.0, mem);
                (MEDIUM, leaf.root)
            }
        } else if header.is_multiply() {
            let a = construct_short(repr, nullable);
            a.init_from_mem(mem);
            (SMALL, a)
        } else {
            let a = construct_plain(repr);
            a.init_from_mem(mem);
            load_enum_values(repr);
            (ENUM, a)
        };
        (*repr).r#type = kind;
        root.set_parent(parent, ndx_in_parent);
    }
}

/// `m_string_enum_values = std::make_unique<ArrayString>(m_alloc)`, attached to
/// the column's distinct values in the spec.
///
/// # Safety
/// `this` must be constructed, with the spec and column of an enum column.
unsafe fn load_enum_values(this: *mut Repr) {
    // SAFETY: the new object is constructed before use. The old one is owned by
    // `this` and is replaced before it is deleted.
    unsafe {
        let fresh = operator_new(L::ArrayString_SIZE);
        ctor_c2(fresh, (*this).alloc);
        let old = (*this).enum_values;
        (*this).enum_values = fresh;
        if !old.is_null() {
            vcall_d0(old);
        }
        let col_ndx = (*this).col_ndx;
        let mut parent = ptr::null_mut();
        let r = spec_get_enumkeys_ref((*this).spec, col_ndx, &mut parent);
        vcall_init_from_ref(fresh, r);
        vcall_set_parent(fresh, parent, col_ndx);
    }
}

/// The deleting destructor.
///
/// # Safety
/// `obj` must be a constructed `ArrayString` from `operator new` that is not used
/// again.
unsafe fn vcall_d0(obj: *mut u8) {
    type DeletingDtor = unsafe extern "C" fn(*mut u8);
    // SAFETY: this slot has this type in every `ArrayPayload`.
    unsafe { vtable_fn::<DeletingDtor>(obj, VSLOT_D0)(obj) }
}

/// `obj->init_from_ref(r)`
///
/// # Safety
/// As for [`init_from_ref`].
unsafe fn vcall_init_from_ref(obj: *mut u8, r: usize) {
    type InitFromRef = unsafe extern "C" fn(*mut u8, usize);
    // SAFETY: this slot has this type in every `ArrayPayload`.
    unsafe { vtable_fn::<InitFromRef>(obj, VSLOT_INIT_FROM_REF)(obj, r) }
}

/// `obj->set_parent(parent, ndx)`
///
/// # Safety
/// `obj` must be constructed. `parent` must outlive its use of it.
unsafe fn vcall_set_parent(obj: *mut u8, parent: *mut u8, ndx: usize) {
    type SetParent = unsafe extern "C" fn(*mut u8, *mut u8, usize);
    // SAFETY: this slot has this type in every `ArrayPayload`.
    unsafe { vtable_fn::<SetParent>(obj, VSLOT_SET_PARENT)(obj, parent, ndx) }
}

/// `void ArrayString::init_from_ref(ref_type) noexcept override` (inline; this
/// object's weak copy is the only one).
///
/// # Safety
/// As for [`init_from_mem`]; `ref` must be a string leaf in the allocator.
#[export_name = "_ZN5realm11ArrayString13init_from_refEm"]
pub unsafe extern "C" fn init_from_ref(this: *mut u8, r#ref: usize) {
    // SAFETY: same contract.
    unsafe {
        let addr = translate((*this.cast::<Repr>()).alloc, r#ref);
        init_from_mem(this, MemRef { addr, r#ref });
    }
}

/// `void ArrayString::init_from_parent()`: `init_from_ref` is a virtual call.
///
/// # Safety
/// As for [`init_from_mem`]; the parent must hold the ref of a string leaf.
#[export_name = "_ZN5realm11ArrayString16init_from_parentEv"]
pub unsafe extern "C" fn init_from_parent(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { vcall_init_from_ref(this, Leaf::of(this).root().get_ref_from_parent()) }
}

/// `void ArrayString::destroy() noexcept`
///
/// # Safety
/// `this` must be constructed. Nothing may use its nodes after this call.
#[export_name = "_ZN5realm11ArrayString7destroyEv"]
pub unsafe extern "C" fn destroy(this: *mut u8) {
    // SAFETY: same contract; an attached leaf has a valid ref.
    unsafe {
        let a = Leaf::of(this).root();
        if a.is_attached() {
            destroy_deep_ref(a.r#ref(), (*this.cast::<Repr>()).alloc);
            detach(this);
        }
    }
}

/// `void ArrayString::detach() noexcept`: back to the just-constructed state.
///
/// # Safety
/// `this` must be constructed.
#[export_name = "_ZN5realm11ArrayString6detachEv"]
pub unsafe extern "C" fn detach(this: *mut u8) {
    let repr = this.cast::<Repr>();
    // SAFETY: same contract. The accessors have trivial destructors, so the old
    // one can be overwritten.
    unsafe {
        Leaf::of(this).root().detach();
        (*repr).arr = construct_short(repr, true).0;
        (*repr).r#type = SMALL;
    }
}

/// `size_t ArrayString::size() const`
///
/// # Safety
/// `this` must be attached.
#[export_name = "_ZNK5realm11ArrayString4sizeEv"]
pub unsafe extern "C" fn size(this: *const u8) -> usize {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Medium(leaf) => leaf.size(),
            leaf => leaf.root().size(),
        }
    }
}

/// `void ArrayString::add(StringData)`
///
/// # Safety
/// `this` must be attached. `value.data` must be null or readable for
/// `value.size` bytes.
#[export_name = "_ZN5realm11ArrayString3addENS_10StringDataE"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: StringData) {
    // SAFETY: same contract.
    unsafe {
        match upgraded_leaf(this, value.size) {
            Leaf::Small(a) => short::insert(a.0, a.size(), value),
            Leaf::Medium(leaf) => small::add(leaf.root.0, as_binary(value), ZERO_TERM),
            Leaf::Big(leaf) => big::add(leaf.0 .0, as_binary(value), ZERO_TERM),
            Leaf::Enum(a, _) => {
                let ndx = a.size();
                a.add(0);
                set(this, ndx, value);
            }
        }
    }
}

/// `void ArrayString::set(size_t, StringData)`
///
/// # Safety
/// As for [`add`], and there must be more than `ndx` elements.
#[export_name = "_ZN5realm11ArrayString3setEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: StringData) {
    // SAFETY: same contract. An enum leaf stores the index of the value, which is
    // added to the values first if it is new.
    unsafe {
        match upgraded_leaf(this, value.size) {
            Leaf::Small(a) => short::set(a.0, ndx, value),
            Leaf::Medium(leaf) => small::set(leaf.root.0, ndx, as_binary(value), ZERO_TERM),
            Leaf::Big(leaf) => big::set(leaf.0 .0, ndx, as_binary(value), ZERO_TERM),
            Leaf::Enum(a, values) => {
                let sz = size(values);
                let mut index = find_first(values, value, 0, sz);
                if index == NPOS {
                    add(values, value);
                    index = sz;
                }
                a.set(ndx, index as i64);
            }
        }
    }
}

/// `void ArrayString::insert(size_t, StringData)`
///
/// # Safety
/// As for [`add`], and there must be at least `ndx` elements.
#[export_name = "_ZN5realm11ArrayString6insertEmNS_10StringDataE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: StringData) {
    // SAFETY: same contract.
    unsafe {
        match upgraded_leaf(this, value.size) {
            Leaf::Small(a) => short::insert(a.0, ndx, value),
            Leaf::Medium(leaf) => small::insert(leaf.root.0, ndx, as_binary(value), ZERO_TERM),
            Leaf::Big(leaf) => big::insert(leaf.0 .0, ndx, as_binary(value), ZERO_TERM),
            Leaf::Enum(a, _) => {
                a.insert(ndx, 0);
                set(this, ndx, value);
            }
        }
    }
}

/// `StringData ArrayString::get(size_t) const`
///
/// # Safety
/// `this` must be attached with more than `ndx` elements.
#[export_name = "_ZNK5realm11ArrayString3getEm"]
pub unsafe extern "C" fn get(this: *const u8, ndx: usize) -> StringData {
    // SAFETY: same contract; an enum leaf's elements are indexes of its values.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(a) => short::get(a.0, ndx),
            Leaf::Medium(leaf) => bin_to_string(leaf.get(ndx)),
            Leaf::Big(leaf) => bin_to_string(leaf.get(ndx)),
            Leaf::Enum(a, values) => get(values, a.get(ndx) as usize),
        }
    }
}

/// `StringData ArrayString::get_legacy(size_t) const`
///
/// # Safety
/// As for [`get`].
#[export_name = "_ZNK5realm11ArrayString10get_legacyEm"]
pub unsafe extern "C" fn get_legacy(this: *const u8, ndx: usize) -> StringData {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Medium(leaf) => {
                let s = small::get_string_legacy(leaf.root.0, ndx);
                StringData { data: s.data, size: s.size }
            }
            _ => get(this, ndx),
        }
    }
}

/// `Mixed ArrayString::get_any(size_t) const override` → `Mixed(get(ndx))`,
/// returned through `sret`. As in C++, a null sets only the type, and the padding
/// is never written.
///
/// # Safety
/// As for [`get`], and `ret` must be writable.
#[export_name = "_ZNK5realm11ArrayString7get_anyEm"]
pub unsafe extern "C" fn get_any(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe {
        let v = get(this, ndx);
        if v.is_null() {
            (*ret).m_type = 0;
        } else {
            (*ret).m_type = MIXED_TYPE_STRING;
            (*ret).w = [v.data as u64, v.size as u64];
        }
    }
    ret
}

/// `bool ArrayString::is_null(size_t) const`
///
/// # Safety
/// As for [`get`].
#[export_name = "_ZNK5realm11ArrayString7is_nullEm"]
pub unsafe extern "C" fn is_null(this: *const u8, ndx: usize) -> bool {
    // SAFETY: same contract; an enum leaf's elements are indexes of its values.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(a) => short::is_null(a.0, ndx),
            Leaf::Medium(leaf) => leaf.is_null(ndx),
            Leaf::Big(leaf) => leaf.is_null(ndx),
            Leaf::Enum(a, values) => is_null(values, a.get(ndx) as usize),
        }
    }
}

/// `void ArrayString::erase(size_t)`
///
/// # Safety
/// As for [`get`]. Nothing may use the element after this call.
#[export_name = "_ZN5realm11ArrayString5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(a) => short::erase(a.0, ndx),
            Leaf::Medium(leaf) => small::erase(leaf.root.0, ndx),
            Leaf::Big(leaf) => leaf.erase(ndx),
            Leaf::Enum(a, _) => a.erase(ndx),
        }
    }
}

/// `void ArrayString::move(ArrayString& dst, size_t ndx)`
///
/// # Safety
/// `this` and `dst` must be attached and different, and `this` must have at
/// least `ndx` elements.
#[export_name = "_ZN5realm11ArrayString4moveERS0_m"]
pub unsafe extern "C-unwind" fn r#move(this: *mut u8, dst: *mut u8, ndx: usize) {
    // SAFETY: every index is below the size, and the elements are copied before
    // they are removed.
    unsafe {
        for i in ndx..size(this) {
            add(dst, get(this, i));
        }
        match Leaf::of(this) {
            Leaf::Small(a) => a.truncate(ndx),
            Leaf::Medium(leaf) => leaf.truncate(ndx),
            Leaf::Big(leaf) => leaf.0.truncate_and_destroy_children(ndx),
            Leaf::Enum(..) => abort(), // REALM_UNREACHABLE
        }
    }
}

/// `void ArrayString::clear()`
///
/// # Safety
/// `this` must be attached. Nothing may use its elements after this call.
#[export_name = "_ZN5realm11ArrayString5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(a) | Leaf::Enum(a, _) => a.truncate(0),
            Leaf::Medium(leaf) => leaf.clear(),
            Leaf::Big(leaf) => leaf.0.truncate_and_destroy_children(0),
        }
    }
}

/// `size_t ArrayString::find_first(StringData, size_t, size_t) const noexcept`
///
/// # Safety
/// `this` must be attached. `end` must be `usize::MAX` or at most its size.
/// `value.data` must be null or readable for `value.size` bytes.
#[export_name = "_ZNK5realm11ArrayString10find_firstENS_10StringDataEmm"]
pub unsafe extern "C" fn find_first(this: *const u8, value: StringData, begin: usize, end: usize) -> usize {
    // SAFETY: same contract.
    unsafe {
        match Leaf::of(this) {
            Leaf::Small(a) => short::find_first(a.0, value, begin, end),
            Leaf::Medium(leaf) => small::find_first(leaf.root.0, as_binary(value), ZERO_TERM, begin, end),
            Leaf::Big(leaf) => big::find_first(leaf.0 .0, as_binary(value), ZERO_TERM, begin, end),
            Leaf::Enum(a, values) => match find_first(values, value, 0, size(values)) {
                NPOS => NPOS,
                index => a.find_first(index as i64, begin, end),
            },
        }
    }
}

/// `lower_bound_string<T>`: the first of `0..n` for which `is_less` is false.
/// The probe order is that of C++, which matters if the strings are not sorted.
fn lower_bound_string(n: usize, is_less: impl Fn(usize) -> bool) -> usize {
    let mut i = 0;
    let mut sz = n;
    while 0 < sz {
        let half = sz / 2;
        let mid = i + half;
        if is_less(mid) {
            i = mid + 1;
            sz -= half + 1;
        } else {
            sz = half;
        }
    }
    i
}

/// `size_t ArrayString::lower_bound(StringData)`
///
/// # Safety
/// `this` must be attached. `value.data` must be null or readable for
/// `value.size` bytes.
#[export_name = "_ZN5realm11ArrayString11lower_boundENS_10StringDataE"]
pub unsafe extern "C" fn lower_bound(this: *mut u8, value: StringData) -> usize {
    // SAFETY: every probe is below the leaf's size, and nothing changes the leaf
    // while its strings are compared.
    unsafe {
        if let Leaf::Enum(..) = Leaf::of(this) {
            return NPOS;
        }
        let value = bytes(value);
        lower_bound_string(size(this), |i| bytes(get(this, i)) < value)
    }
}

/// `ArrayString::Type ArrayString::upgrade_leaf(size_t value_size)`
///
/// # Safety
/// `this` must be attached.
#[export_name = "_ZN5realm11ArrayString12upgrade_leafEm"]
pub unsafe extern "C-unwind" fn upgrade_leaf(this: *mut u8, value_size: usize) -> u32 {
    // SAFETY: same contract; `upgraded_leaf` keeps the type up to date.
    unsafe {
        upgraded_leaf(this, value_size);
        (*this.cast::<Repr>()).r#type
    }
}

/// Room for a leaf accessor on the stack.
type LeafBuf<const SIZE: usize> = MaybeUninit<[u64; SIZE]>;
const _: () = assert!(L::ArraySmallBlobs_SIZE.is_multiple_of(8) && L::ArrayBigBlobs_SIZE.is_multiple_of(8));

/// Change the leaf to a format that can hold a value of `value_size` bytes, if it
/// is not one already, and return it.
///
/// # Safety
/// `this` must be attached.
unsafe fn upgraded_leaf(this: *mut u8, value_size: usize) -> Leaf {
    let repr = this.cast::<Repr>();
    // SAFETY: the new leaf is complete before the old one is destroyed, and the
    // old accessor is not used after a constructor overwrites it. The order of the
    // calls decides where each node is allocated.
    unsafe {
        let old = Leaf::of(this);
        let root = old.root();
        match old {
            Leaf::Big(_) | Leaf::Enum(..) => return old,
            Leaf::Medium(_) if value_size <= MEDIUM_STRING_MAX_SIZE => return old,
            Leaf::Small(_) if value_size <= SMALL_STRING_MAX_SIZE => return old,
            Leaf::Small(_) if value_size <= MEDIUM_STRING_MAX_SIZE => {
                // Upgrade root leaf from small to medium strings
                let mut buf = LeafBuf::<{ L::ArraySmallBlobs_SIZE / 8 }>::uninit();
                let new = SmallBlobs::construct_at(buf.as_mut_ptr().cast(), (*repr).alloc);
                new.create(); // Throws
                for i in 0..root.size() {
                    small::add(new.root.0, as_binary(short::get(root.0, i)), ZERO_TERM); // Throws
                }
                let (parent, ndx_in_parent) = (root.parent(), root.ndx_in_parent());
                root.destroy();

                let leaf = construct_medium(repr);
                small::init_from_mem(leaf.root.0, new.root.get_mem());
                leaf.root.set_parent(parent, ndx_in_parent);
                leaf.root.update_parent(); // Throws
                (*repr).r#type = MEDIUM;
                return Leaf::Medium(leaf);
            }
            Leaf::Small(_) | Leaf::Medium(_) => {}
        }

        // Upgrade root leaf from small or medium to big strings
        let mut buf = LeafBuf::<{ L::ArrayBigBlobs_SIZE / 8 }>::uninit();
        let new = BigBlobs::construct_at(buf.as_mut_ptr().cast(), (*repr).alloc, true);
        new.create(); // Throws
        for i in 0..size(this) {
            big::add(new.0 .0, as_binary(get(this, i)), ZERO_TERM); // Throws
        }
        let (parent, ndx_in_parent) = (root.parent(), root.ndx_in_parent());
        match old {
            Leaf::Medium(leaf) => leaf.destroy(),
            _ => root.destroy(),
        }

        let leaf = construct_big(repr, true);
        leaf.0.init_from_mem(new.0.get_mem());
        leaf.0.set_parent(parent, ndx_in_parent);
        leaf.0.update_parent(); // Throws
        (*repr).r#type = BIG;
        Leaf::Big(leaf)
    }
}

/// `void ArrayString::verify() const`: empty without `REALM_DEBUG`.
#[export_name = "_ZNK5realm11ArrayString6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

// --- RTTI, vtable, destructors ------------------------------------------------------

pub mod rtti {
    use crate::abi::layout as L;

    #[repr(transparent)]
    pub struct Slot(*const u8);
    // SAFETY: a slot is a constant that nothing writes to.
    unsafe impl Sync for Slot {}

    use crate::node::array_payload_d2;

    extern "C" {
        #[link_name = "_ZdlPvm"]
        fn operator_delete_sized(p: *mut u8, size: usize);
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
    ///
    /// # Safety
    /// `this` must be a constructed `ArrayString` that is not used again.
    #[export_name = "_ZN5realm11ArrayStringD2Ev"]
    pub unsafe extern "C" fn dtor_d2(this: *mut u8) {
        let repr = this.cast::<super::Repr>();
        // SAFETY: a constructed object owns its values, if it has any.
        unsafe {
            (*repr).vptr = VTABLE.as_ptr().cast::<u8>().wrapping_add(L::ArrayString_VT_PAYLOAD);
            let values = (*repr).enum_values;
            if !values.is_null() {
                super::vcall_d0(values);
            }
        }
        array_payload_d2(this);
    }
    /// # Safety
    /// As for [`dtor_d2`].
    #[export_name = "_ZN5realm11ArrayStringD1Ev"]
    pub unsafe extern "C" fn dtor_d1(this: *mut u8) {
        // SAFETY: same contract.
        unsafe { dtor_d2(this) };
    }
    /// # Safety
    /// As for [`dtor_d2`], and `this` must come from `operator new`.
    #[export_name = "_ZN5realm11ArrayStringD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        // SAFETY: same contract.
        unsafe {
            dtor_d2(this);
            operator_delete_sized(this, L::ArrayString_SIZE);
        }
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
