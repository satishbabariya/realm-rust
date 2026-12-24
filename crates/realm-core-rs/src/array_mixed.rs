//! Port of `upstream/src/realm/array_mixed.cpp`.
//!
//! `ArrayMixed` is the leaf for Mixed columns, Mixed lists and dictionary
//! values. It is a `type_HasRefs` array with up to six slots:
//!
//! | slot | array | holds |
//! |---|---|---|
//! | 0 | `m_composite` | one packed word per element |
//! | 1 | `m_ints` | big ints, float/double bits, ObjKeys |
//! | 2 | `m_int_pairs` | timestamps, Decimal128, typed links (two words each) |
//! | 3 | `m_strings` (ArrayString) | strings, binaries, ObjectId and UUID bytes |
//! | 4 | `m_refs` | nested collection refs (created on demand) |
//! | 5 | keys | nested collection keys (created on demand) |
//!
//! Each composite word is `value << 8 | payload_idx << 5 | (data_type + 1)`.
//! `value` is the inline value itself, for ints that fit in 32 bits and for
//! bools, or else an index into a payload array. Payload arrays are kept dense:
//! erasing an element moves the payload array's last entry into the hole and
//! rewrites the one composite word that pointed at it (`replace_index`). That
//! move order is on disk, so it is mirrored exactly.
//!
//! ## Object layout (measured, see abi/layout.rs)
//!
//! `class ArrayMixed : public ArrayPayload, private Array` — 1080 bytes:
//! payload vptr at 0, `Array` at 8, then `m_composite`, `m_ints`,
//! `m_int_pairs` (Array), `m_strings` (ArrayString, 512 bytes) and `m_refs`
//! (ArrayRef). The vtable, typeinfo and inline virtuals are emitted by other
//! objects too (no key function here), so only the 26 out-of-line members are
//! sole definitions.
//!
//! ## ABI
//!
//! `Mixed` is 24 bytes and trivially copyable. By value it is passed in memory
//! (on the stack), and it is returned through sret.

use crate::abi::array::{
    destroy_deep_ref, destroy_ref, stack_array, translate, ArrayPtr, MemRef,
};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;

const ARRAY_BASE: usize = L::ArrayMixed_ARRAY_BASE;
const _: () = assert!(ARRAY_BASE == 8);
const _: () = assert!(L::ArrayMixed_SIZE == 1080);
/// `this` as an `ArrayParent*` (`const_cast<ArrayMixed*>(this)` passed to
/// `set_parent`).
const PARENT_BASE: usize = ARRAY_BASE + L::Array_ARRAYPARENT_BASE;

const NPOS: usize = usize::MAX;

// payload indices
const PAYLOAD_IDX_TYPE: usize = 0;
const PAYLOAD_IDX_INT: usize = 1;
const PAYLOAD_IDX_PAIR: usize = 2;
const PAYLOAD_IDX_STR: usize = 3;
const PAYLOAD_IDX_REF: usize = 4;
const PAYLOAD_IDX_KEY: usize = 5;
const PAYLOAD_IDX_SIZE: usize = 6;

const S_DATA_TYPE_MASK: i64 = 0b0001_1111;
const S_PAYLOAD_IDX_MASK: i64 = 0b1110_0000;
const S_PAYLOAD_IDX_SHIFT: i64 = 5;
const S_DATA_SHIFT: i64 = 8;

// DataType values (data_type.hpp)
const TYPE_INT: i32 = 0;
const TYPE_BOOL: i32 = 1;
const TYPE_STRING: i32 = 2;
const TYPE_BINARY: i32 = 4;
const TYPE_TIMESTAMP: i32 = 8;
const TYPE_FLOAT: i32 = 9;
const TYPE_DOUBLE: i32 = 10;
const TYPE_DECIMAL: i32 = 11;
const TYPE_LINK: i32 = 12;
const TYPE_OBJECT_ID: i32 = 15;
const TYPE_TYPED_LINK: i32 = 16;
const TYPE_UUID: i32 = 17;

const TYPE_NORMAL: i32 = L::NodeHeader_type_Normal;
const TYPE_HAS_REFS: i32 = L::NodeHeader_type_HasRefs;

/// `realm::Mixed`: `uint32_t m_type` then a 16-byte union at 8.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mixed {
    pub m_type: u32,
    pub _pad: u32,
    pub w: [u64; 2],
}
const _: () = assert!(core::mem::size_of::<Mixed>() == L::Mixed_SIZE);
const _: () = assert!(L::Mixed_m_type == 0 && L::Mixed_int_val == 8 && L::Mixed_string_val == 8);
const _: () = assert!(L::Mixed_date_val == 8 && L::Mixed_link_val == 8 && L::Mixed_id_val == 8);
const _: () = assert!(L::Mixed_uuid_val == 8 && L::Mixed_decimal_val == 8 && L::Mixed_float_val == 8);
const _: () = assert!(L::ObjLink_m_obj_key == 0 && L::ObjLink_m_table_key == 8);
const _: () = assert!(L::Timestamp_m_seconds == 0 && L::Timestamp_m_nanoseconds == 8 && L::Timestamp_m_is_null == 12);

impl Mixed {
    #[inline]
    fn null() -> Self {
        Mixed { m_type: 0, _pad: 0, w: [0; 2] }
    }
    #[inline]
    fn with(data_type: i32) -> Self {
        Mixed { m_type: (data_type + 1) as u32, _pad: 0, w: [0; 2] }
    }
    #[inline]
    fn val(&mut self) -> *mut u8 {
        (self as *mut Mixed).cast::<u8>().wrapping_add(8)
    }
    #[inline]
    fn cval(&self) -> *const u8 {
        (self as *const Mixed).cast::<u8>().wrapping_add(8)
    }
    /// `DataType get_type() const` → `DataType(m_type - 1)`
    #[inline]
    fn get_type(&self) -> i32 {
        self.m_type.wrapping_sub(1) as i32
    }
    #[inline]
    fn is_null(&self) -> bool {
        self.m_type == 0
    }
    #[inline]
    fn is_type(&self, t: i32) -> bool {
        self.m_type == (t + 1) as u32
    }
    #[inline]
    fn int_val(&self) -> i64 {
        self.w[0] as i64
    }
}

/// `realm::StringData` / `BinaryData` — `{const char*, size_t}`, in two registers.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringData {
    pub data: *const u8,
    pub size: usize,
}
const _: () = assert!(core::mem::size_of::<StringData>() == L::StringData_SIZE);

extern "C" {
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ArrayString3getEm"]
    fn array_string_get(this: *const u8, ndx: usize) -> StringData;
    #[allow(clashing_extern_declarations)]
    #[link_name = "_ZNK5realm11ArrayString4sizeEv"]
    fn array_string_size(this: *const u8) -> usize;
    #[link_name = "_ZN5realm11ArrayString13init_from_memENS_6MemRefE"]
    fn array_string_init_from_mem(this: *mut u8, mem: MemRef);
    #[link_name = "_ZN5realm11ArrayString6detachEv"]
    fn array_string_detach(this: *mut u8);
    #[link_name = "_ZN5realm11ArrayString7destroyEv"]
    fn array_string_destroy(this: *mut u8);
    #[link_name = "_ZN5realm5Mixed25data_types_are_comparableENS_8DataTypeES1_"]
    fn mixed_data_types_are_comparable(l: i32, r: i32) -> bool;
    #[link_name = "_ZNK5realm5Mixed7compareERKS0_"]
    fn mixed_compare(this: *const Mixed, other: *const Mixed) -> i32;
    #[link_name = "_ZTVN5realm10ArrayMixedE"]
    static ARRAY_MIXED_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm5ArrayE"]
    static ARRAY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm8ArrayRefE"]
    static ARRAY_REF_VTABLE: [*const u8; 0];
}

extern "C-unwind" {
    #[link_name = "_ZN5realm11ArrayStringC1ERNS_9AllocatorE"]
    fn array_string_ctor(this: *mut u8, alloc: *const u8);
    #[link_name = "_ZN5realm11ArrayString6createEv"]
    fn array_string_create(this: *mut u8);
    #[link_name = "_ZN5realm11ArrayString3addENS_10StringDataE"]
    fn array_string_add(this: *mut u8, value: StringData);
    #[link_name = "_ZN5realm11ArrayString3setEmNS_10StringDataE"]
    fn array_string_set(this: *mut u8, ndx: usize, value: StringData);
    #[link_name = "_ZN5realm11ArrayString5eraseEm"]
    fn array_string_erase(this: *mut u8, ndx: usize);
}

// ---------------------------------------------------------------------------
// Member accessors
// ---------------------------------------------------------------------------

#[inline]
unsafe fn base(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().add(ARRAY_BASE))
}
#[inline]
unsafe fn composite(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().add(L::ArrayMixed_m_composite))
}
#[inline]
unsafe fn ints(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().add(L::ArrayMixed_m_ints))
}
#[inline]
unsafe fn int_pairs(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().add(L::ArrayMixed_m_int_pairs))
}
#[inline]
unsafe fn refs(this: *const u8) -> ArrayPtr {
    ArrayPtr(this.cast_mut().add(L::ArrayMixed_m_refs))
}
#[inline]
unsafe fn strings(this: *const u8) -> *mut u8 {
    this.cast_mut().add(L::ArrayMixed_m_strings)
}
#[inline]
unsafe fn as_parent(this: *const u8) -> *mut u8 {
    this.cast_mut().add(PARENT_BASE)
}

/// `ArrayString::m_arr` — the `Array*` the inline ArrayString members forward to.
#[inline]
unsafe fn strings_arr(this: *const u8) -> ArrayPtr {
    ArrayPtr(*(strings(this).add(L::ArrayString_m_arr) as *const *mut u8))
}

#[inline]
unsafe fn strings_size(this: *const u8) -> usize {
    array_string_size(strings(this))
}

/// `Array::get_alloc()` of the base.
#[inline]
unsafe fn alloc(this: *const u8) -> *const u8 {
    base(this).alloc_ptr()
}

/// `DataType get_type(size_t ndx) const`
#[inline]
unsafe fn get_type_at(this: *const u8, ndx: usize) -> i32 {
    ((composite(this).get(ndx) & S_DATA_TYPE_MASK) - 1) as i32
}

#[inline]
fn payload_index(val: i64) -> usize {
    ((val & S_PAYLOAD_IDX_MASK) >> S_PAYLOAD_IDX_SHIFT) as usize
}

/// `Array keys(Array::get_alloc()); keys.set_parent(this, payload_idx_key);
/// keys.init_from_ref(ref);` — the caller keeps the StackArray alive.
macro_rules! keys_from_ref {
    ($keys:ident, $this:expr, $ref:expr) => {
        let mut storage = stack_array(alloc($this));
        let $keys = storage.ptr();
        $keys.set_parent(as_parent($this), PAYLOAD_IDX_KEY);
        $keys.init_from_ref($ref);
    };
}

// ---------------------------------------------------------------------------
// Constructor
// ---------------------------------------------------------------------------

/// `ArrayMixed::ArrayMixed(Allocator&)`. The inline Array/Node constructors set
/// the vptrs, `m_alloc` and the default member initialisers. Fields the C++
/// leaves indeterminate (`m_ref`, bounds, ...) are zero here.
#[export_name = "_ZN5realm10ArrayMixedC2ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn ctor_base(this: *mut u8, a: *const u8) {
    core::ptr::write_bytes(this, 0, L::ArrayMixed_SIZE);
    let w = |off: usize, p: *const u8| *(this.add(off) as *mut *const u8) = p;
    let am = (&raw const ARRAY_MIXED_VTABLE).cast::<u8>();
    let ar = (&raw const ARRAY_VTABLE).cast::<u8>();
    let rf = (&raw const ARRAY_REF_VTABLE).cast::<u8>();
    w(0, am.add(L::ArrayMixed_VT_PAYLOAD));
    w(ARRAY_BASE, am.add(L::ArrayMixed_VT_NODE));
    w(PARENT_BASE, am.add(L::ArrayMixed_VT_PARENT));
    w(ARRAY_BASE + L::Array_m_alloc, a);
    for off in [L::ArrayMixed_m_composite, L::ArrayMixed_m_ints, L::ArrayMixed_m_int_pairs] {
        w(off, ar.add(L::Array_VT_NODE));
        w(off + L::Array_ARRAYPARENT_BASE, ar.add(L::Array_VT_PARENT));
        w(off + L::Array_m_alloc, a);
    }
    array_string_ctor(strings(this), a);
    let r = L::ArrayMixed_m_refs;
    w(r, rf.add(L::ArrayRef_VT_NODE));
    w(r + L::Array_ARRAYPARENT_BASE, rf.add(L::ArrayRef_VT_PARENT));
    w(r + L::Array_m_alloc, a);
    composite(this).set_parent(as_parent(this), PAYLOAD_IDX_TYPE);
}

#[export_name = "_ZN5realm10ArrayMixedC1ERNS_9AllocatorE"]
pub unsafe extern "C-unwind" fn ctor_complete(this: *mut u8, a: *const u8) {
    ctor_base(this, a);
}

// ---------------------------------------------------------------------------
// Exported members
// ---------------------------------------------------------------------------

#[export_name = "_ZN5realm10ArrayMixed6createEv"]
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    base(this).create_sized(TYPE_HAS_REFS, false, PAYLOAD_IDX_SIZE, 0);
    composite(this).create_sized(TYPE_NORMAL, false, 0, 0);
    composite(this).update_parent();
}

#[export_name = "_ZN5realm10ArrayMixed13init_from_memENS_6MemRefE"]
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    base(this).init_from_mem(mem);
    composite(this).init_from_parent();
    ints(this).detach();
    int_pairs(this).detach();
    array_string_detach(strings(this));
    refs(this).detach();
}

#[export_name = "_ZN5realm10ArrayMixed3addENS_5MixedE"]
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: Mixed) {
    if value.is_null() {
        composite(this).add(0);
        return;
    }
    let v = store(this, &value);
    composite(this).add(v);
}

#[export_name = "_ZN5realm10ArrayMixed3setEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: Mixed) {
    let old_type = get_type_at(this, ndx);
    // Overwriting a collection with a value of another type destroys the
    // collection and its key.
    let destroy_collection = !value.is_type(old_type);

    if value.is_null() {
        set_null(this, ndx);
    } else {
        erase_linked_payload(this, ndx, (destroy_collection) as u32);
        let v = store(this, &value);
        composite(this).set(ndx, v);
    }

    if destroy_collection && base(this).size() > PAYLOAD_IDX_KEY {
        let r = base(this).get_as_ref(PAYLOAD_IDX_KEY);
        if r != 0 {
            keys_from_ref!(keys, this, r);
            if ndx < keys.size() {
                keys.set(ndx, 0);
            }
        }
    }
}

#[export_name = "_ZN5realm10ArrayMixed6insertEmNS_5MixedE"]
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: Mixed) {
    if value.is_null() {
        composite(this).insert(ndx, 0);
    } else {
        let v = store(this, &value);
        composite(this).insert(ndx, v);
    }
    if base(this).size() > PAYLOAD_IDX_KEY {
        let r = base(this).get_as_ref(PAYLOAD_IDX_KEY);
        if r != 0 {
            keys_from_ref!(keys, this, r);
            keys.insert(ndx, 0);
        }
    }
}

#[export_name = "_ZN5realm10ArrayMixed8set_nullEm"]
pub unsafe extern "C-unwind" fn set_null(this: *mut u8, ndx: usize) {
    let val = composite(this).get(ndx);
    if val != 0 {
        erase_linked_payload(this, ndx, (true) as u32);
        composite(this).set(ndx, 0);
    }
}

/// `Mixed ArrayMixed::get(size_t) const` — sret.
#[export_name = "_ZNK5realm10ArrayMixed3getEm"]
pub unsafe extern "C-unwind" fn get(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    ret.write(get_(this, ndx));
    ret
}

unsafe fn get_(this: *const u8, ndx: usize) -> Mixed {
    let val = composite(this).get(ndx);
    if val == 0 {
        return Mixed::null();
    }
    let int_val = val >> S_DATA_SHIFT;
    let mut payload_ndx = int_val as usize;
    let ty = ((val & S_DATA_TYPE_MASK) - 1) as i32;
    match ty {
        TYPE_INT => {
            let mut m = Mixed::with(TYPE_INT);
            if val & S_PAYLOAD_IDX_MASK != 0 {
                ensure_int_array(this);
                m.w[0] = ints(this).get(payload_ndx) as u64;
            } else {
                m.w[0] = int_val as u64;
            }
            m
        }
        TYPE_BOOL => {
            let mut m = Mixed::with(TYPE_BOOL);
            *m.val() = (int_val != 0) as u8;
            m
        }
        TYPE_FLOAT => {
            ensure_int_array(this);
            // type_punning<float>(int64): the low 4 bytes
            let bits = ints(this).get(payload_ndx) as u64 as u32;
            // Mixed(float): the null float (0x7fc000aa) becomes a null Mixed
            if bits == 0x7fc0_00aa {
                return Mixed::null();
            }
            let mut m = Mixed::with(TYPE_FLOAT);
            m.val().cast::<u32>().write_unaligned(bits);
            m
        }
        TYPE_DOUBLE => {
            ensure_int_array(this);
            let bits = ints(this).get(payload_ndx) as u64;
            if bits == 0x7ff8_0000_0000_00aa {
                return Mixed::null();
            }
            let mut m = Mixed::with(TYPE_DOUBLE);
            m.w[0] = bits;
            m
        }
        TYPE_STRING | TYPE_BINARY => {
            ensure_string_array(this);
            let s = array_string_get(strings(this), payload_ndx);
            // Mixed(StringData) / Mixed(BinaryData): a null data pointer is null
            if s.data.is_null() {
                return Mixed::null();
            }
            let mut m = Mixed::with(ty);
            m.w[0] = s.data as u64;
            m.w[1] = s.size as u64;
            m
        }
        TYPE_TIMESTAMP => {
            ensure_int_pair_array(this);
            payload_ndx <<= 1;
            let seconds = int_pairs(this).get(payload_ndx);
            let nanos = int_pairs(this).get(payload_ndx + 1) as i32;
            // Timestamp(int64, int32) is never null
            let mut m = Mixed::with(TYPE_TIMESTAMP);
            let p = m.val();
            p.cast::<i64>().write_unaligned(seconds);
            p.add(L::Timestamp_m_nanoseconds).cast::<i32>().write_unaligned(nanos);
            *p.add(L::Timestamp_m_is_null) = 0;
            m
        }
        TYPE_OBJECT_ID => {
            ensure_string_array(this);
            let s = array_string_get(strings(this), payload_ndx);
            let mut m = Mixed::with(TYPE_OBJECT_ID);
            core::ptr::copy_nonoverlapping(s.data, m.val(), L::ObjectId_SIZE);
            m
        }
        TYPE_DECIMAL => {
            ensure_int_pair_array(this);
            payload_ndx <<= 1;
            let d = Decimal128 {
                w: [
                    int_pairs(this).get(payload_ndx) as u64,
                    int_pairs(this).get(payload_ndx + 1) as u64,
                ],
            };
            // Mixed(Decimal128): a null decimal is a null Mixed
            if d.is_null() {
                return Mixed::null();
            }
            let mut m = Mixed::with(TYPE_DECIMAL);
            m.w = d.w;
            m
        }
        TYPE_LINK => {
            ensure_int_array(this);
            let key = ints(this).get(payload_ndx);
            // Mixed(ObjKey): ObjKey(-1) is null
            if key == -1 {
                return Mixed::null();
            }
            let mut m = Mixed::with(TYPE_LINK);
            m.w[0] = key as u64;
            m
        }
        TYPE_TYPED_LINK => {
            ensure_int_pair_array(this);
            payload_ndx <<= 1;
            let table_key = int_pairs(this).get(payload_ndx) as u64 as u32;
            let obj_key = int_pairs(this).get(payload_ndx + 1);
            // Mixed(ObjLink): null unless both keys are valid
            const TABLE_KEY_NULL: u32 = u32::MAX >> 1;
            if !(table_key != TABLE_KEY_NULL && obj_key != -1) {
                return Mixed::null();
            }
            let mut m = Mixed::with(TYPE_TYPED_LINK);
            m.w[0] = obj_key as u64; // ObjLink::m_obj_key at 0
            m.w[1] = table_key as u64; // ObjLink::m_table_key at 8
            m
        }
        TYPE_UUID => {
            ensure_string_array(this);
            let s = array_string_get(strings(this), payload_ndx);
            let mut m = Mixed::with(TYPE_UUID);
            core::ptr::copy_nonoverlapping(s.data, m.val(), L::UUID_SIZE);
            m
        }
        _ => {
            if payload_index(val) == PAYLOAD_IDX_REF {
                ensure_ref_array(this);
                // Mixed(ref_type, CollectionType): m_type = type + 1
                let mut m = Mixed::with(ty);
                m.w[0] = refs(this).get(payload_ndx) as u64;
                return m;
            }
            Mixed::null()
        }
    }
}

#[export_name = "_ZN5realm10ArrayMixed5clearEv"]
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    composite(this).truncate(0);
    ints(this).destroy();
    int_pairs(this).destroy();
    array_string_destroy(strings(this));
    refs(this).destroy_deep();
    let b = base(this);
    b.set(PAYLOAD_IDX_INT, 0);
    b.set(PAYLOAD_IDX_PAIR, 0);
    b.set(PAYLOAD_IDX_STR, 0);
    if b.size() > PAYLOAD_IDX_REF {
        b.set(PAYLOAD_IDX_REF, 0);
    }
    if b.size() > PAYLOAD_IDX_KEY {
        let r = b.get_as_ref(PAYLOAD_IDX_KEY);
        if r != 0 {
            destroy_ref(r, composite(this).alloc_ptr());
            b.set(PAYLOAD_IDX_KEY, 0);
        }
    }
}

#[export_name = "_ZN5realm10ArrayMixed5eraseEm"]
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    erase_linked_payload(this, ndx, (true) as u32);
    composite(this).erase(ndx);
    if base(this).size() > PAYLOAD_IDX_KEY {
        let r = base(this).get_as_ref(PAYLOAD_IDX_KEY);
        if r != 0 {
            keys_from_ref!(keys, this, r);
            keys.erase(ndx);
        }
    }
}

#[export_name = "_ZN5realm10ArrayMixed4moveERS0_m"]
pub unsafe extern "C-unwind" fn move_(this: *mut u8, dst: *mut u8, ndx: usize) {
    let sz = composite(this).size();
    let mut i = ndx;
    let original_dst_size = composite(dst).size();
    while i < sz {
        let val = get_(this, i);
        i += 1;
        add(dst, val);
    }
    if base(this).size() > PAYLOAD_IDX_KEY {
        let r = base(this).get_as_ref(PAYLOAD_IDX_KEY);
        if r != 0 {
            ensure_keys(dst);
            keys_from_ref!(keys, this, r);
            let mut j = original_dst_size;
            let mut k = ndx;
            while k < sz {
                set_key(dst, j, keys.get(k));
                k += 1;
                j += 1;
            }
            keys.truncate(ndx);
        }
    }
    while i > ndx {
        i -= 1;
        erase_linked_payload(this, i, (false) as u32);
    }
    composite(this).truncate(ndx);
}

#[export_name = "_ZNK5realm10ArrayMixed10find_firstENS_5MixedEmm"]
pub unsafe extern "C-unwind" fn find_first(this: *const u8, value: Mixed, begin: usize, mut end: usize) -> usize {
    if value.is_null() {
        return composite(this).find_first(0, begin, end);
    }
    let ty = value.get_type();
    if end == NPOS {
        end = composite(this).size();
    }
    for i in begin..end {
        if mixed_data_types_are_comparable(get_type_at(this, i), ty) {
            let v = get_(this, i);
            if mixed_compare(&v, &value) == 0 {
                return i;
            }
        }
    }
    NPOS
}

#[export_name = "_ZN5realm10ArrayMixed11ensure_keysEv"]
pub unsafe extern "C-unwind" fn ensure_keys(this: *mut u8) -> bool {
    let b = base(this);
    if b.size() < PAYLOAD_IDX_KEY + 1 || b.get(PAYLOAD_IDX_KEY) == 0 {
        let mut storage = stack_array(alloc(this));
        let keys = storage.ptr();
        keys.set_parent(as_parent(this), PAYLOAD_IDX_KEY);
        keys.create_sized(TYPE_NORMAL, false, composite(this).size(), 0);
        keys.update_parent();
        return false;
    }
    true
}

#[export_name = "_ZNK5realm10ArrayMixed8find_keyEl"]
pub unsafe extern "C" fn find_key(this: *const u8, key: i64) -> usize {
    let r = base(this).get_as_ref(PAYLOAD_IDX_KEY);
    if r != 0 {
        let mut storage = stack_array(alloc(this));
        let keys = storage.ptr();
        keys.init_from_ref(r);
        return keys.find_first(key, 0, NPOS);
    }
    NPOS // realm::not_found
}

#[export_name = "_ZN5realm10ArrayMixed7set_keyEml"]
pub unsafe extern "C-unwind" fn set_key(this: *mut u8, ndx: usize, key: i64) {
    let mut storage = stack_array(alloc(this));
    let keys = storage.ptr();
    ensure_array_accessor(this, keys.0, PAYLOAD_IDX_KEY);
    while keys.size() <= ndx {
        keys.add(0);
    }
    keys.set(ndx, key);
}

#[export_name = "_ZNK5realm10ArrayMixed7get_keyEm"]
pub unsafe extern "C" fn get_key(this: *const u8, ndx: usize) -> i64 {
    let mut storage = stack_array(alloc(this));
    let keys = storage.ptr();
    let r = base(this).get_as_ref(PAYLOAD_IDX_KEY);
    if r != 0 {
        keys.init_from_ref(r);
        return if ndx < keys.size() { keys.get(ndx) } else { 0 };
    }
    0
}

/// `void ArrayMixed::verify() const` — `// TODO: Implement` upstream.
#[export_name = "_ZNK5realm10ArrayMixed6verifyEv"]
pub extern "C" fn verify(_this: *const u8) {}

#[export_name = "_ZNK5realm10ArrayMixed21ensure_array_accessorERNS_5ArrayEm"]
pub unsafe extern "C-unwind" fn ensure_array_accessor(this: *const u8, arr: *mut u8, ndx_in_parent: usize) {
    let a = ArrayPtr(arr);
    if !a.is_attached() {
        let r = base(this).get_as_ref(ndx_in_parent);
        a.set_parent(as_parent(this), ndx_in_parent);
        if r != 0 {
            a.init_from_ref(r);
        } else {
            a.create_sized(
                if ndx_in_parent == PAYLOAD_IDX_REF { TYPE_HAS_REFS } else { TYPE_NORMAL },
                false,
                0,
                0,
            );
            a.update_parent();
        }
    }
}

#[export_name = "_ZNK5realm10ArrayMixed16ensure_int_arrayEv"]
pub unsafe extern "C-unwind" fn ensure_int_array(this: *const u8) {
    ensure_array_accessor(this, ints(this).0, PAYLOAD_IDX_INT);
}

#[export_name = "_ZNK5realm10ArrayMixed21ensure_int_pair_arrayEv"]
pub unsafe extern "C-unwind" fn ensure_int_pair_array(this: *const u8) {
    ensure_array_accessor(this, int_pairs(this).0, PAYLOAD_IDX_PAIR);
}

#[export_name = "_ZNK5realm10ArrayMixed19ensure_string_arrayEv"]
pub unsafe extern "C-unwind" fn ensure_string_array(this: *const u8) {
    let s = strings(this);
    // ArrayString::is_attached() → m_arr->is_attached()
    if !strings_arr(this).is_attached() {
        let r = base(this).get_as_ref(PAYLOAD_IDX_STR);
        // ArrayString::set_parent → m_arr->set_parent
        strings_arr(this).set_parent(as_parent(this), PAYLOAD_IDX_STR);
        if r != 0 {
            // ArrayString::init_from_ref (inline)
            let sa = *(s.add(L::ArrayString_m_alloc) as *const *const u8);
            array_string_init_from_mem(s, MemRef { addr: translate(sa, r), r#ref: r });
        } else {
            array_string_create(s);
            // ArrayString::update_parent → m_arr->update_parent (m_arr may
            // have changed in create)
            strings_arr(this).update_parent();
        }
    }
}

#[export_name = "_ZNK5realm10ArrayMixed16ensure_ref_arrayEv"]
pub unsafe extern "C-unwind" fn ensure_ref_array(this: *const u8) {
    while base(this).size() < PAYLOAD_IDX_REF + 1 {
        base(this).add(0);
    }
    ensure_array_accessor(this, refs(this).0, PAYLOAD_IDX_REF);
}

#[export_name = "_ZN5realm10ArrayMixed13replace_indexEmmm"]
pub unsafe extern "C-unwind" fn replace_index(this: *mut u8, old_ndx: usize, new_ndx: usize, payload_arr_index: usize) {
    if old_ndx != new_ndx {
        let c = composite(this);
        let sz = c.size();
        for i in 0..sz {
            let val = c.get(i);
            if payload_index(val) == payload_arr_index && (val >> S_DATA_SHIFT) == old_ndx as i64 {
                c.set(i, (new_ndx << S_DATA_SHIFT) as i64 | (val & 0xff));
                return;
            }
        }
    }
}

#[export_name = "_ZN5realm10ArrayMixed20erase_linked_payloadEmb"]
pub unsafe extern "C-unwind" fn erase_linked_payload(this: *mut u8, ndx: usize, free_linked_arrays: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let free_linked_arrays: bool = free_linked_arrays as u8 != 0;
    let val = composite(this).get(ndx);
    let payload_arr_index = payload_index(val);

    if payload_arr_index == 0 {
        return;
    }
    let mut erase_ndx = (val >> S_DATA_SHIFT) as usize;
    // Clean up current value by moving last over
    match payload_arr_index {
        PAYLOAD_IDX_INT => {
            ensure_int_array(this);
            let m = ints(this);
            let last_ndx = m.size() - 1;
            if erase_ndx != last_ndx {
                m.set(erase_ndx, m.get(last_ndx));
                replace_index(this, last_ndx, erase_ndx, payload_arr_index);
            }
            m.erase(last_ndx);
        }
        PAYLOAD_IDX_STR => {
            ensure_string_array(this);
            let s = strings(this);
            let last_ndx = strings_size(this) - 1;
            if erase_ndx != last_ndx {
                let tmp = array_string_get(s, last_ndx);
                // std::string tmp_val(tmp.data(), tmp.size()); a copy, because
                // set() may reallocate the leaf tmp points into. The copy's
                // data pointer is never null, even when empty.
                let mut tmp_val: Vec<u8> = Vec::with_capacity(tmp.size.max(1));
                if tmp.size > 0 {
                    tmp_val.extend_from_slice(core::slice::from_raw_parts(tmp.data, tmp.size));
                }
                array_string_set(s, erase_ndx, StringData { data: tmp_val.as_ptr(), size: tmp_val.len() });
                replace_index(this, last_ndx, erase_ndx, payload_arr_index);
            }
            array_string_erase(s, last_ndx);
        }
        PAYLOAD_IDX_PAIR => {
            ensure_int_pair_array(this);
            let m = int_pairs(this);
            let last_ndx = m.size() - 2;
            erase_ndx <<= 1;
            if erase_ndx != last_ndx {
                m.set(erase_ndx, m.get(last_ndx));
                m.set(erase_ndx + 1, m.get(last_ndx + 1));
                replace_index(this, last_ndx >> 1, erase_ndx >> 1, payload_arr_index);
            }
            m.truncate(last_ndx);
        }
        PAYLOAD_IDX_REF => {
            ensure_ref_array(this);
            let m = refs(this);
            let last_ndx = m.size() - 1;
            let old_ref = m.get(erase_ndx) as usize;
            if erase_ndx != last_ndx {
                m.set(erase_ndx, m.get(last_ndx));
                replace_index(this, last_ndx, erase_ndx, payload_arr_index);
            }
            m.erase(last_ndx);
            if old_ref != 0 && free_linked_arrays {
                destroy_deep_ref(old_ref, composite(this).alloc_ptr());
            }
        }
        _ => {}
    }
}

#[export_name = "_ZN5realm10ArrayMixed5storeERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn store(this: *mut u8, value: *const Mixed) -> i64 {
    let value = &*value;
    let ty = value.get_type();
    let p = value.cval();
    let idx = |ndx: usize, payload: usize| ((ndx << S_DATA_SHIFT) as i64) | ((payload as i64) << S_PAYLOAD_IDX_SHIFT);
    let val: i64 = match ty {
        TYPE_INT => {
            let int_val = value.int_val();
            if i32::MIN as i64 <= int_val && int_val <= i32::MAX as i64 {
                ((int_val as u64) << S_DATA_SHIFT) as i64
            } else {
                ensure_int_array(this);
                let ndx = ints(this).size();
                ints(this).add(int_val);
                idx(ndx, PAYLOAD_IDX_INT)
            }
        }
        TYPE_BOOL => ((*p != 0) as i64) << S_DATA_SHIFT,
        TYPE_FLOAT => {
            ensure_int_array(this);
            let ndx = ints(this).size();
            // type_punning<int64_t>(float): upper 4 bytes zero
            ints(this).add(p.cast::<u32>().read_unaligned() as i64);
            idx(ndx, PAYLOAD_IDX_INT)
        }
        TYPE_DOUBLE => {
            ensure_int_array(this);
            let ndx = ints(this).size();
            ints(this).add(value.w[0] as i64);
            idx(ndx, PAYLOAD_IDX_INT)
        }
        TYPE_STRING | TYPE_BINARY => {
            ensure_string_array(this);
            let ndx = strings_size(this);
            let sd = StringData { data: value.w[0] as *const u8, size: value.w[1] as usize };
            array_string_add(strings(this), sd);
            idx(ndx, PAYLOAD_IDX_STR)
        }
        TYPE_TIMESTAMP => {
            ensure_int_pair_array(this);
            let ndx = int_pairs(this).size() / 2;
            let seconds = p.cast::<i64>().read_unaligned();
            let nanos = p.add(L::Timestamp_m_nanoseconds).cast::<i32>().read_unaligned();
            int_pairs(this).add(seconds);
            int_pairs(this).add(nanos as i64);
            idx(ndx, PAYLOAD_IDX_PAIR)
        }
        TYPE_OBJECT_ID => {
            ensure_string_array(this);
            let ndx = strings_size(this);
            let mut buffer = [0u8; L::ObjectId_SIZE];
            core::ptr::copy_nonoverlapping(p, buffer.as_mut_ptr(), L::ObjectId_SIZE);
            array_string_add(strings(this), StringData { data: buffer.as_ptr(), size: L::ObjectId_SIZE });
            idx(ndx, PAYLOAD_IDX_STR)
        }
        TYPE_DECIMAL => {
            ensure_int_pair_array(this);
            let ndx = int_pairs(this).size() / 2;
            int_pairs(this).add(value.w[0] as i64);
            int_pairs(this).add(value.w[1] as i64);
            idx(ndx, PAYLOAD_IDX_PAIR)
        }
        TYPE_LINK => {
            ensure_int_array(this);
            let ndx = ints(this).size();
            ints(this).add(value.int_val());
            idx(ndx, PAYLOAD_IDX_INT)
        }
        TYPE_TYPED_LINK => {
            ensure_int_pair_array(this);
            let ndx = int_pairs(this).size() / 2;
            let obj_key = value.w[0] as i64; // m_obj_key at 0
            let table_key = value.w[1] as u32; // m_table_key at 8
            int_pairs(this).add(table_key as i64);
            int_pairs(this).add(obj_key);
            idx(ndx, PAYLOAD_IDX_PAIR)
        }
        TYPE_UUID => {
            ensure_string_array(this);
            let ndx = strings_size(this);
            let mut bytes = [0u8; L::UUID_SIZE];
            core::ptr::copy_nonoverlapping(p, bytes.as_mut_ptr(), L::UUID_SIZE);
            array_string_add(strings(this), StringData { data: bytes.as_ptr(), size: L::UUID_SIZE });
            idx(ndx, PAYLOAD_IDX_STR)
        }
        _ => {
            // type_List or type_Dictionary
            ensure_ref_array(this);
            let ndx = refs(this).size();
            refs(this).add(value.int_val()); // get_ref()
            idx(ndx, PAYLOAD_IDX_REF)
        }
    };
    val.wrapping_add(ty as i64 + 1)
}

// ---------------------------------------------------------------------------
// `class ArrayRef : public Array` — its vtable, typeinfo and (trivial)
// destructors are weak/COMDAT, emitted only by this object and cluster.cpp's.
// The constructor above references the vtable, and the linker satisfies a lazy
// symbol from the first archive member that defines it, which is
// array_mixed.cpp.o. So they are defined here too. A strong definition beats
// the weak copy in cluster.cpp.o. Layout read from `objdump -r` of the oracle
// object.
// ---------------------------------------------------------------------------

pub mod array_ref {
    use crate::abi::layout as L;

    #[repr(transparent)]
    pub struct Slot(*const u8);
    unsafe impl Sync for Slot {}

    extern "C" {
        #[link_name = "_ZdlPvm"]
        fn operator_delete_sized(p: *mut u8, size: usize);
        #[link_name = "_ZTVN10__cxxabiv120__si_class_type_infoE"]
        static SI_CLASS_TYPE_INFO_VTABLE: [*const u8; 0];
        #[link_name = "_ZTIN5realm5ArrayE"]
        static TYPEINFO_ARRAY: u8;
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
    }

    const fn fp(f: unsafe extern "C" fn()) -> Slot {
        Slot(f as *const u8)
    }
    const fn word(v: i64) -> Slot {
        Slot(v as usize as *const u8)
    }

    /// `~ArrayRef()` — `~Array` and `~Node` are trivial: nothing to do.
    #[export_name = "_ZN5realm8ArrayRefD2Ev"]
    pub extern "C" fn dtor_d2(_this: *mut u8) {}
    #[export_name = "_ZN5realm8ArrayRefD1Ev"]
    pub extern "C" fn dtor_d1(_this: *mut u8) {}
    #[export_name = "_ZN5realm8ArrayRefD0Ev"]
    pub unsafe extern "C" fn dtor_d0(this: *mut u8) {
        operator_delete_sized(this, L::ArrayRef_SIZE);
    }
    #[export_name = "_ZThn56_N5realm8ArrayRefD1Ev"]
    pub extern "C" fn thunk56_d1(_this: *mut u8) {}
    #[export_name = "_ZThn56_N5realm8ArrayRefD0Ev"]
    pub unsafe extern "C" fn thunk56_d0(this: *mut u8) {
        dtor_d0(this.sub(L::Array_ARRAYPARENT_BASE));
    }

    #[export_name = "_ZTSN5realm8ArrayRefE"]
    pub static TYPEINFO_NAME: [u8; 18] = *b"N5realm8ArrayRefE\0";

    #[export_name = "_ZTIN5realm8ArrayRefE"]
    pub static TYPEINFO: [Slot; 3] = [
        Slot((&raw const SI_CLASS_TYPE_INFO_VTABLE).cast::<u8>().wrapping_add(16)),
        Slot(TYPEINFO_NAME.as_ptr()),
        Slot(&raw const TYPEINFO_ARRAY),
    ];

    #[export_name = "_ZTVN5realm8ArrayRefE"]
    pub static VTABLE: [Slot; 14] = [
        word(0),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(dtor_d1 as *const u8),
        Slot(dtor_d0 as *const u8),
        fp(node_calc_byte_len_),
        fp(node_calc_item_count_),
        fp(array_update_child_ref_),
        fp(array_get_child_ref_),
        word(-(L::Array_ARRAYPARENT_BASE as i64)),
        Slot(TYPEINFO.as_ptr().cast()),
        Slot(thunk56_d1 as *const u8),
        Slot(thunk56_d0 as *const u8),
        fp(thunk56_get_child_ref_),
        fp(thunk56_update_child_ref_),
    ];
    const _: () = assert!(L::ArrayRef_SIZE == 0x70);
    const _: () = assert!(L::ArrayRef_VT_NODE == 0x10 && L::ArrayRef_VT_PARENT == 0x50);
}
