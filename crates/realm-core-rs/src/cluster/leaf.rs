//! Leaf column accessors built on the Rust stack, the way `cluster.cpp` builds
//! `T arr(m_alloc);` for each column type in `do_create`, `do_insert_row`,
//! `do_insert_column`, `do_move`, `do_erase` and `dump_objects`.
//!
//! Every accessor is placement-constructed with the class's real vtable (the
//! leaf's own virtuals are reached from out-of-line code: `Node::alloc` calls
//! `calc_byte_len`, `Array::init_from_parent` calls `init_from_ref`), and is never
//! moved afterwards. Composite leaves (`ArrayString`, `ArrayBinary`, `ArrayMixed`,
//! `ArrayTimestamp`) are built by their out-of-line constructors and destroyed by
//! their destructors; the other destructors only reset vptrs and are not mirrored.
//!
//! Vtable address points (from the oracle's stores):
//! - Array-first payload leaves (`ArrayInteger`, `ArrayIntNull`, `ArrayBoolNull`):
//!   Array vptr `+0x10`, ArrayParent (at +56) `+0x68`, ArrayPayload (at +0x70) `+0x98`.
//! - `ArrayRef`: `+0x10`, ArrayParent `+0x50`.
//! - ArrayPayload-first leaves with a private `Array` at +8 (`ArrayKey`,
//!   `ArrayTypedLink`, `ArrayBacklink`): `+0x10`, `+0x58`, ArrayParent (at +64) `+0x98`.
//! - `ArrayDecimal128`: `+0x10`, `+0x60`, `+0xa0`.
//! - `BasicArray<T>` (Node at 0, ArrayPayload at +56): `+0x10`, `+0x58`. The
//!   `BasicArrayNull<T>` accessors use the `BasicArray<T>` vtable: the two differ
//!   only in `get_any`, the destructor and the typeinfo, none of which is reached
//!   here (`BasicArrayNull`'s vtable is first emitted by cluster.o itself).

use super::*;
use crate::abi::decimal::Decimal128;
use crate::array_blob::BinaryData;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Int,
    IntNull,
    BoolNull,
    Float,
    Double,
    String,
    Binary,
    Mixed,
    Timestamp,
    Decimal,
    ObjectIdNull,
    UuidNull,
    Key,
    TypedLink,
    Backlink,
    Ref,
}

extern "C" {
    #[link_name = "_ZTVN5realm12ArrayIntNullE"]
    static ARRAY_INT_NULL_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm13ArrayBoolNullE"]
    static ARRAY_BOOL_NULL_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm8ArrayRefE"]
    static ARRAY_REF_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm8ArrayKeyE"]
    static ARRAY_KEY_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm13ArrayBacklinkE"]
    static ARRAY_BACKLINK_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIfEE"]
    static BASIC_ARRAY_FLOAT_VTABLE: [*const u8; 0];
    #[link_name = "_ZTVN5realm10BasicArrayIdEE"]
    static BASIC_ARRAY_DOUBLE_VTABLE: [*const u8; 0];

}
extern "C-unwind" {
    #[link_name = "_ZN5realm10ArrayMixedD1Ev"]
    fn array_mixed_d1(this: *mut u8);
    #[link_name = "_ZN5realm14ArrayTimestampD1Ev"]
    fn array_timestamp_d1(this: *mut u8);
}

/// Storage for one leaf accessor (`ArrayMixed`, 1080 bytes, is the largest).
#[repr(C, align(16))]
pub(crate) struct LeafBuf {
    buf: [u64; 136],
    kind: Option<Kind>,
}
const _: () = assert!(L::ArrayMixed_SIZE <= 136 * 8 && L::ArrayString_SIZE <= 136 * 8);
const _: () = assert!(L::ArrayTimestamp_SIZE <= 136 * 8 && L::ArrayBinary_SIZE <= 136 * 8);

impl LeafBuf {
    pub(crate) fn new() -> Self {
        LeafBuf { buf: [0; 136], kind: None }
    }

    /// `T arr(alloc);`
    pub(crate) unsafe fn construct(&mut self, kind: Kind, alloc: *const u8) -> Leaf {
        let p = self.buf.as_mut_ptr().cast::<u8>();
        construct_at(p, kind, alloc);
        self.kind = Some(kind);
        Leaf { p, kind }
    }
}

/// Placement-construct the leaf accessor `kind` at `p` (`new (p) T(alloc)`).
pub(crate) unsafe fn construct_at(p: *mut u8, kind: Kind, alloc: *const u8) {
        match kind {
            Kind::Int => {
                let vt = crate::array_integer::rtti::VTABLE.as_ptr().cast::<u8>();
                array_first(p, vt, L::ArrayInteger_VT_NODE, L::ArrayInteger_VT_PARENT, L::ArrayInteger_VT_PAYLOAD, alloc);
            }
            Kind::IntNull => {
                let vt = (&raw const ARRAY_INT_NULL_VTABLE).cast::<u8>();
                array_first(p, vt, L::ArrayIntNull_VT_NODE, L::ArrayIntNull_VT_PARENT, L::ArrayIntNull_VT_PAYLOAD, alloc);
            }
            Kind::BoolNull => {
                let vt = (&raw const ARRAY_BOOL_NULL_VTABLE).cast::<u8>();
                array_first(p, vt, 0x10, 0x68, 0x98, alloc);
            }
            Kind::Ref => {
                let vt = (&raw const ARRAY_REF_VTABLE).cast::<u8>();
                crate::abi::array::construct_array_at(p, vt.add(L::ArrayRef_VT_NODE), vt.add(L::ArrayRef_VT_PARENT), alloc);
            }
            Kind::Float | Kind::Double => {
                let vt = if kind == Kind::Float {
                    (&raw const BASIC_ARRAY_FLOAT_VTABLE).cast::<u8>()
                } else {
                    (&raw const BASIC_ARRAY_DOUBLE_VTABLE).cast::<u8>()
                };
                core::ptr::write_bytes(p, 0, L::Node_SIZE + 8);
                *fld::<*const u8>(p, 0) = vt.add(0x10);
                *fld::<*const u8>(p, L::Node_SIZE) = vt.add(0x58);
                *fld::<*const u8>(p, L::Array_m_alloc) = alloc;
            }
            Kind::Key => payload_first(p, (&raw const ARRAY_KEY_VTABLE).cast(), 0x58, 0x98, alloc),
            Kind::Backlink => payload_first(p, (&raw const ARRAY_BACKLINK_VTABLE).cast(), 0x58, 0x98, alloc),
            Kind::TypedLink => payload_first(p, realm_rs_cl_vt_typed_link(), 0x58, 0x98, alloc),
            Kind::Decimal => {
                payload_first(p, crate::array_decimal128::VTABLE.as_ptr().cast(), 0x60, 0xa0, alloc)
            }
            Kind::ObjectIdNull => object_id::null_ctor_complete(p, alloc),
            Kind::UuidNull => uuid::null_ctor_complete(p, alloc),
            Kind::String => crate::array_string::ctor_c1(p, alloc),
            Kind::Binary => crate::array_binary::ctor_c1(p, alloc),
            Kind::Mixed => crate::array_mixed::ctor_complete(p, alloc),
            Kind::Timestamp => crate::array_timestamp::ctor_complete(p, alloc),
        }
}

impl Drop for LeafBuf {
    fn drop(&mut self) {
        let p = self.buf.as_mut_ptr().cast::<u8>();
        unsafe {
            match self.kind {
                Some(Kind::String) => crate::array_string::rtti::dtor_d1(p),
                Some(Kind::Binary) => crate::array_binary::blob_classes::dtor_d1(p),
                Some(Kind::Mixed) => array_mixed_d1(p),
                Some(Kind::Timestamp) => array_timestamp_d1(p),
                _ => {}
            }
        }
    }
}

unsafe fn array_first(p: *mut u8, vt: *const u8, node: usize, parent: usize, payload: usize, alloc: *const u8) {
    core::ptr::write_bytes(p, 0, L::Array_SIZE + 8);
    *fld::<*const u8>(p, 0) = vt.add(node);
    *fld::<*const u8>(p, L::Array_ARRAYPARENT_BASE) = vt.add(parent);
    *fld::<*const u8>(p, L::Array_SIZE) = vt.add(payload);
    *fld::<*const u8>(p, L::Array_m_alloc) = alloc;
}

pub(crate) unsafe fn payload_first(p: *mut u8, vt: *const u8, array: usize, parent: usize, alloc: *const u8) {
    core::ptr::write_bytes(p, 0, 8 + L::Array_SIZE);
    *fld::<*const u8>(p, 0) = vt.add(0x10);
    *fld::<*const u8>(p, 8) = vt.add(array);
    *fld::<*const u8>(p, 8 + L::Array_ARRAYPARENT_BASE) = vt.add(parent);
    *fld::<*const u8>(p, 8 + L::Array_m_alloc) = alloc;
}

/// A constructed leaf accessor.
#[derive(Clone, Copy)]
pub(crate) struct Leaf {
    pub(crate) p: *mut u8,
    pub(crate) kind: Kind,
}

/// `null::get_null_float<float>()` / `<double>()`
const NULL_FLOAT: u32 = 0x7fc0_00aa;
const NULL_DOUBLE: u64 = 0x7ff8_0000_0000_00aa;
static EMPTY: [u8; 1] = [0];

/// `std::optional<T>` as passed by `const&`: the value, then `engaged`.
#[repr(C)]
struct Opt<const N: usize> {
    v: [u8; N],
    engaged: bool,
}
// std::optional<ObjectId> / std::optional<UUID>: value bytes, then the flag.
const _: () = assert!(core::mem::size_of::<Opt<12>>() == L::ObjectId_SIZE + 1);
const _: () = assert!(core::mem::size_of::<Opt<16>>() == L::UUID_SIZE + 1);

impl Leaf {
    /// The `Array`/`Node` base (for `ArrayString`/`ArrayBinary`: `*m_arr`).
    pub(crate) unsafe fn base(self) -> ArrayPtr {
        match self.kind {
            Kind::Int | Kind::IntNull | Kind::BoolNull | Kind::Ref | Kind::Float | Kind::Double => ArrayPtr(self.p),
            Kind::String => ArrayPtr(*fld::<*mut u8>(self.p, L::ArrayString_m_arr)),
            Kind::Binary => ArrayPtr(*fld::<*mut u8>(self.p, L::ArrayBinary_m_arr)),
            _ => ArrayPtr(self.p.add(8)),
        }
    }

    pub(crate) unsafe fn alloc(self) -> *const u8 {
        match self.kind {
            Kind::String => *fld::<*const u8>(self.p, L::ArrayString_m_alloc),
            Kind::Binary => *fld::<*const u8>(self.p, L::ArrayBinary_m_alloc),
            _ => self.base().alloc_ptr(),
        }
    }

    /// `arr.set_parent(parent, ndx)`
    pub(crate) unsafe fn set_parent(self, parent: *mut u8, ndx: usize) {
        self.base().set_parent(parent, ndx);
    }

    /// `arr.update_parent()`
    pub(crate) unsafe fn update_parent(self) {
        self.base().update_parent();
    }

    /// `arr.init_from_ref(ref)`
    pub(crate) unsafe fn init_from_ref(self, r: usize) {
        match self.kind {
            Kind::IntNull => crate::array_integer::init_from_ref(self.p, r),
            Kind::Float | Kind::Double => node_init_from_mem(self.base(), translate(self.alloc(), r), r),
            Kind::String => crate::array_string::init_from_ref(self.p, r),
            Kind::Binary => crate::array_binary::init_from_ref(self.p, r),
            Kind::Mixed => crate::array_mixed::init_from_mem(self.p, MemRef { addr: translate(self.alloc(), r), r#ref: r }),
            Kind::Timestamp => {
                crate::array_timestamp::init_from_mem(self.p, MemRef { addr: translate(self.alloc(), r), r#ref: r })
            }
            _ => self.base().init_from_ref(r),
        }
    }

    /// `arr.init_from_parent()`
    pub(crate) unsafe fn init_from_parent(self) {
        match self.kind {
            Kind::IntNull => crate::array_integer::init_from_parent(self.p),
            Kind::String => crate::array_string::init_from_parent(self.p),
            Kind::Binary => crate::array_binary::init_from_parent(self.p),
            _ => {
                let r = self.base().get_ref_from_parent();
                self.init_from_ref(r);
            }
        }
    }

    /// `set_spec<T>(arr, col_ndx)`: only `ArrayString` has a spec.
    pub(crate) unsafe fn set_spec(self, tree: *const u8, col_ndx: u32) {
        if self.kind == Kind::String {
            crate::cluster_tree::tree_set_spec(tree, self.p, col_ndx);
        }
    }

    /// `arr.create()`
    pub(crate) unsafe fn create(self) {
        let a = self.base();
        match self.kind {
            Kind::Int | Kind::BoolNull | Kind::Key | Kind::TypedLink => a.create(L::NodeHeader_type_Normal, false),
            Kind::Backlink | Kind::Ref => a.create(L::NodeHeader_type_HasRefs, false),
            Kind::IntNull => {
                let mem = crate::array_integer::create_array(L::NodeHeader_type_Normal, (false) as u32, 0, a.alloc_ptr());
                crate::array_integer::init_from_mem(self.p, mem);
            }
            Kind::Float | Kind::Double => {
                // BasicArray<T>::create → create_array(0, alloc) (inline):
                // max(calc_aligned_byte_size(0), initial_capacity) = 128 bytes.
                let width = if self.kind == Kind::Float { 4 } else { 8 };
                let byte_size = core::cmp::max(8usize, 128);
                let mem = crate::node::allocator_alloc(a.alloc_ptr(), byte_size);
                crate::node::init_header(mem.addr, false, false, false, L::NodeHeader_wtype_Multiply, width, 0, byte_size);
                node_init_from_mem(a, mem.addr, mem.r#ref);
            }
            Kind::Decimal | Kind::ObjectIdNull | Kind::UuidNull => {
                let mem = crate::abi::array::create_static(
                    L::NodeHeader_type_Normal,
                    false,
                    L::NodeHeader_wtype_Multiply,
                    0,
                    0,
                    a.alloc_ptr(),
                );
                a.init_from_mem(mem);
            }
            Kind::String => crate::array_string::create(self.p),
            Kind::Binary => crate::array_binary::create(self.p),
            Kind::Mixed => crate::array_mixed::create(self.p),
            Kind::Timestamp => crate::array_timestamp::create(self.p),
        }
    }

    /// `arr.get_ref()`
    pub(crate) unsafe fn get_ref(self) -> usize {
        self.base().r#ref()
    }

    /// `arr.insert(ndx, init_val.is_null() ? T::default_value(nullable) :
    /// init_val.get<U>())` (`do_insert_row<T>`).
    pub(crate) unsafe fn insert_value(self, ndx: usize, v: &Mixed, nullable: bool) {
        let null = v.m_type == 0;
        let a = self.base();
        match self.kind {
            Kind::Int => a.insert(ndx, if null { 0 } else { v.w[0] as i64 }),
            Kind::IntNull => {
                let val = if null { if nullable { None } else { Some(0) } } else { Some(v.w[0] as i64) };
                self.int_null_insert(ndx, val);
            }
            Kind::BoolNull => {
                let val = if null { if nullable { None } else { Some(false) } } else { Some(v.w[0] as u8 != 0) };
                a.insert(ndx, match val {
                    Some(b) => b as i64,
                    None => 3,
                });
            }
            Kind::Float => {
                let bits = if null { if nullable { NULL_FLOAT } else { 0 } } else { v.w[0] as u32 };
                basic_insert(a, ndx, bits as u64, 4);
            }
            Kind::Double => {
                let bits = if null { if nullable { NULL_DOUBLE } else { 0 } } else { v.w[0] };
                basic_insert(a, ndx, bits, 8);
            }
            Kind::String => {
                let s = if null { default_string(nullable) } else { StringData { data: v.w[0] as *const u8, size: v.w[1] as usize } };
                crate::array_string::insert(self.p, ndx, s);
            }
            Kind::Binary => {
                let b = if null { default_binary(nullable) } else { BinaryData { data: v.w[0] as *const u8, size: v.w[1] as usize } };
                crate::array_binary::insert(self.p, ndx, b);
            }
            Kind::Timestamp => {
                let t = if null { default_timestamp(nullable) } else { core::ptr::read(v.w.as_ptr().cast::<Timestamp>()) };
                crate::array_timestamp::insert(self.p, ndx, t);
            }
            Kind::Decimal => {
                let d = if null { default_decimal(nullable) } else { core::ptr::read(v.w.as_ptr().cast::<Decimal128>()) };
                crate::array_decimal128::insert(self.p, ndx, d);
            }
            Kind::ObjectIdNull => {
                let mut o = Opt::<12> { v: [0; 12], engaged: false };
                if !null {
                    core::ptr::copy_nonoverlapping(v.w.as_ptr().cast::<u8>(), o.v.as_mut_ptr(), 12);
                    o.engaged = true;
                } else {
                    o.engaged = !nullable;
                }
                object_id::null_insert(self.p, ndx, (&raw const o).cast());
            }
            Kind::UuidNull => {
                let mut o = Opt::<16> { v: [0; 16], engaged: false };
                if !null {
                    core::ptr::copy_nonoverlapping(v.w.as_ptr().cast::<u8>(), o.v.as_mut_ptr(), 16);
                    o.engaged = true;
                } else {
                    o.engaged = !nullable;
                }
                uuid::null_insert(self.p, ndx, (&raw const o).cast());
            }
            Kind::Backlink | Kind::Ref => a.insert(ndx, 0),
            Kind::Mixed | Kind::Key | Kind::TypedLink => unreachable!(),
        }
    }

    /// `ArrayIntNull::insert(ndx, value)` (inline).
    unsafe fn int_null_insert(self, ndx: usize, val: Option<i64>) {
        let a = self.base();
        match val {
            Some(x) => {
                crate::array_integer::avoid_null_collision(self.p, x);
                a.insert(ndx + 1, x);
            }
            None => a.insert(ndx + 1, a.get(0)),
        }
    }

    /// `arr.add(T::default_value(nullable))` (`do_insert_column<T>`).
    pub(crate) unsafe fn add_default(self, nullable: bool) {
        let a = self.base();
        match self.kind {
            Kind::Int | Kind::Key | Kind::Backlink => a.add(0),
            Kind::IntNull => {
                // ArrayIntNull::add (inline)
                if nullable {
                    a.add(a.get(0));
                } else {
                    crate::array_integer::avoid_null_collision(self.p, 0);
                    a.add(0);
                }
            }
            Kind::BoolNull => a.add(if nullable { 3 } else { 0 }),
            Kind::Float => basic_insert(a, a.size(), if nullable { NULL_FLOAT as u64 } else { 0 }, 4),
            Kind::Double => basic_insert(a, a.size(), if nullable { NULL_DOUBLE } else { 0 }, 8),
            Kind::String => crate::array_string::add(self.p, default_string(nullable)),
            Kind::Binary => crate::array_binary::add(self.p, default_binary(nullable)),
            Kind::Mixed => crate::array_mixed::add(self.p, Mixed { m_type: 0, _pad: 0, w: [0; 2] }),
            Kind::Timestamp => {
                // add(v) → insert(m_seconds.size(), v); ArrayIntNull::size() = m_size - 1.
                let secs = ArrayPtr(self.p.add(L::ArrayTimestamp_m_seconds));
                crate::array_timestamp::insert(self.p, secs.size() - 1, default_timestamp(nullable));
            }
            Kind::Decimal => crate::array_decimal128::insert(self.p, a.size(), default_decimal(nullable)),
            Kind::ObjectIdNull => {
                let o = Opt::<12> { v: [0; 12], engaged: !nullable };
                object_id::null_add(self.p, (&raw const o).cast());
            }
            Kind::UuidNull => {
                let o = Opt::<16> { v: [0; 16], engaged: !nullable };
                uuid::null_add(self.p, (&raw const o).cast());
            }
            Kind::TypedLink => {
                // ObjLink{}: ((0x7fffffff + 1) & 0x7fffffff, -1 + 1)
                a.add(0);
                a.add(0);
            }
            Kind::Ref => a.add(0),
        }
    }

    /// `values.erase(ndx)` (`do_erase<T>`).
    pub(crate) unsafe fn erase(self, ndx: usize) {
        let a = self.base();
        match self.kind {
            Kind::Int | Kind::BoolNull | Kind::Key | Kind::Ref => a.erase(ndx),
            Kind::IntNull => a.erase(ndx + 1),
            Kind::Float => basic_erase(a, ndx, 4),
            Kind::Double => basic_erase(a, ndx, 8),
            Kind::String => crate::array_string::erase(self.p, ndx),
            Kind::Binary => crate::array_binary::erase(self.p, ndx),
            Kind::Mixed => crate::array_mixed::erase(self.p, ndx),
            Kind::Timestamp => {
                ArrayPtr(self.p.add(L::ArrayTimestamp_m_seconds)).erase(ndx + 1);
                ArrayPtr(self.p.add(L::ArrayTimestamp_m_nanoseconds)).erase(ndx);
            }
            Kind::Decimal => crate::array_decimal128::erase(self.p, ndx),
            Kind::ObjectIdNull => object_id::erase(self.p, ndx),
            Kind::UuidNull => uuid::erase(self.p, ndx),
            Kind::TypedLink => {
                let n = ndx << 1;
                a.erase_range(n, n + 2);
            }
            Kind::Backlink => crate::array_backlink::erase(self.p, ndx),
        }
    }

    /// `src.move(dst, ndx)` (`do_move<T>`).
    pub(crate) unsafe fn move_to(self, dst: Leaf, ndx: usize) {
        let (a, d) = (self.base(), dst.base());
        match self.kind {
            Kind::Int | Kind::BoolNull | Kind::Key | Kind::Backlink | Kind::Ref => crate::array::move_to(a.0, d.0, ndx),
            Kind::TypedLink => crate::array::move_to(a.0, d.0, ndx << 1),
            Kind::IntNull => crate::array_integer::r#move(self.p, dst.p, ndx),
            Kind::Float | Kind::Double => {
                // BasicArray<T>::move (inline): dst.add(get(i)) for each, then truncate(ndx).
                let w = if self.kind == Kind::Float { 4 } else { 8 };
                for i in ndx..a.size() {
                    let bits = if w == 4 { *a.data().cast::<u32>().add(i) as u64 } else { *a.data().cast::<u64>().add(i) };
                    basic_insert(d, d.size(), bits, w);
                }
                basic_truncate(a, ndx);
            }
            Kind::String => crate::array_string::r#move(self.p, dst.p, ndx),
            Kind::Binary => crate::array_binary::r#move(self.p, dst.p, ndx),
            Kind::Mixed => crate::array_mixed::move_(self.p, dst.p, ndx),
            Kind::Timestamp => {
                crate::array_integer::r#move(self.p.add(L::ArrayTimestamp_m_seconds), dst.p.add(L::ArrayTimestamp_m_seconds), ndx);
                crate::array::move_to(
                    self.p.add(L::ArrayTimestamp_m_nanoseconds),
                    dst.p.add(L::ArrayTimestamp_m_nanoseconds),
                    ndx,
                );
            }
            Kind::Decimal => crate::array_decimal128::move_(self.p, dst.p, ndx),
            Kind::ObjectIdNull => object_id::move_(self.p, dst.p, ndx),
            Kind::UuidNull => uuid::move_(self.p, dst.p, ndx),
        }
    }
}

fn default_string(nullable: bool) -> StringData {
    if nullable {
        StringData { data: core::ptr::null(), size: 0 }
    } else {
        StringData { data: EMPTY.as_ptr(), size: 0 }
    }
}
fn default_binary(nullable: bool) -> BinaryData {
    if nullable {
        BinaryData { data: core::ptr::null(), size: 0 }
    } else {
        BinaryData { data: EMPTY.as_ptr(), size: 0 }
    }
}
/// `Timestamp{}` (null) or `Timestamp{0, 0}`.
fn default_timestamp(nullable: bool) -> Timestamp {
    Timestamp { seconds: 0, nanoseconds: 0, is_null: nullable }
}
/// `Decimal128(realm::null())` or `Decimal128(0)`.
unsafe fn default_decimal(nullable: bool) -> Decimal128 {
    let mut d = core::mem::MaybeUninit::<Decimal128>::uninit();
    if nullable {
        crate::decimal128::ctor_null_c1(d.as_mut_ptr());
    } else {
        crate::decimal128::ctor_int_c1(d.as_mut_ptr(), 0);
    }
    d.assume_init()
}

/// `Node::init_from_mem(MemRef)` (inline).
pub(crate) unsafe fn node_init_from_mem(a: ArrayPtr, header: *mut u8, r: usize) {
    *fld::<usize>(a.0, L::Array_m_ref) = r;
    a.set_data_field(header.add(8));
    a.set_size_field(crate::abi::array::get_size_from_header(header));
}

/// `BasicArray<T>::insert(ndx, value)` (`sizeof(T) == w`; `bits` is the value's
/// bit pattern).
pub(crate) unsafe fn basic_insert(a: ArrayPtr, ndx: usize, bits: u64, w: usize) {
    a.copy_on_write();
    let old_size = a.size();
    crate::node::node_alloc(a.0, old_size + 1, w);
    let data = a.data();
    if ndx != old_size {
        core::ptr::copy(data.add(ndx * w), data.add((ndx + 1) * w), (old_size - ndx) * w);
    }
    if w == 4 {
        *data.cast::<u32>().add(ndx) = bits as u32;
    } else {
        *data.cast::<u64>().add(ndx) = bits;
    }
}

/// `BasicArray<T>::erase(ndx)` (inline in cluster.o).
pub(crate) unsafe fn basic_erase(a: ArrayPtr, ndx: usize, w: usize) {
    a.copy_on_write();
    let size = a.size();
    if ndx < size - 1 {
        let data = a.data();
        core::ptr::copy(data.add((ndx + 1) * w), data.add(ndx * w), (size - ndx - 1) * w);
    }
    a.set_size_field(size - 1);
    a.set_header_size(size - 1);
}

/// `BasicArray<T>::truncate(size)` (inline in cluster.o).
pub(crate) unsafe fn basic_truncate(a: ArrayPtr, to_size: usize) {
    a.copy_on_write();
    a.set_size_field(to_size);
    a.set_header_size(to_size);
}
