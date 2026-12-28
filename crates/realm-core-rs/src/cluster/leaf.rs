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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomData;
use core::mem::offset_of;
use core::ptr;

use crate::abi::array::{construct_array_at, create_static, translate, Array, ArrayCell, ArrayPtr, MemRef};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_fixed_bytes::{object_id, uuid, Opt};
use crate::array_integer::NullableInts;
use crate::basic_array::BasicArray;
use crate::types::{BinaryData, Mixed, StringData, Timestamp};
use crate::{array_backlink, array_binary, array_decimal128, array_integer, array_mixed, array_string, array_timestamp};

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
// A macro in query/arrays.rs defines them, without a path.
extern "C-unwind" {
    #[link_name = "_ZN5realm10ArrayMixedD1Ev"]
    fn array_mixed_d1(this: *mut u8);
    #[link_name = "_ZN5realm14ArrayTimestampD1Ev"]
    fn array_timestamp_d1(this: *mut u8);
}

impl Kind {
    /// `sizeof` the class.
    pub(crate) const fn size(self) -> usize {
        match self {
            Kind::Int | Kind::IntNull | Kind::BoolNull => size_of::<ArrayFirst>(),
            Kind::Float | Kind::Double => L::Node_SIZE + size_of::<*const u8>(),
            Kind::String => L::ArrayString_SIZE,
            Kind::Binary => L::ArrayBinary_SIZE,
            Kind::Mixed => L::ArrayMixed_SIZE,
            Kind::Timestamp => L::ArrayTimestamp_SIZE,
            Kind::Ref => L::Array_SIZE,
            Kind::Decimal
            | Kind::ObjectIdNull
            | Kind::UuidNull
            | Kind::Key
            | Kind::TypedLink
            | Kind::Backlink => size_of::<PayloadFirst>(),
        }
    }
}

/// Storage for one leaf accessor (`ArrayMixed`, 1080 bytes, is the largest).
#[repr(C, align(16))]
pub(crate) struct LeafBuf {
    buf: [u64; 136],
    /// The class of the accessor in `buf`, if there is one.
    kind: Option<Kind>,
}
const _: () = assert!(L::ArrayMixed_SIZE <= 136 * 8 && L::ArrayString_SIZE <= 136 * 8);
const _: () = assert!(L::ArrayTimestamp_SIZE <= 136 * 8 && L::ArrayBinary_SIZE <= 136 * 8);

impl LeafBuf {
    pub(crate) fn new() -> Self {
        LeafBuf { buf: [0; 136], kind: None }
    }

    /// `T arr(alloc);`, which is not attached. It replaces an accessor that is there without a
    /// call of its destructor.
    ///
    /// # Safety
    /// `alloc` must be a valid allocator that outlives the buffer. The buffer must stay in place
    /// from now on.
    pub(crate) unsafe fn construct(&mut self, kind: Kind, alloc: *const u8) -> Leaf<'_> {
        let p = self.buf.as_mut_ptr().cast::<u8>();
        // SAFETY: same contract. The buffer has room for every class.
        unsafe {
            construct_at(p, kind, alloc);
            self.kind = Some(kind);
            Leaf::from_ptr(p, kind)
        }
    }
}

/// Placement-construct the leaf accessor `kind` at `p` (`new (p) T(alloc)`).
///
/// # Safety
/// `p` must be writable, aligned to 8 bytes and have room for the class. `alloc` must be a valid
/// allocator that outlives the accessor.
pub(crate) unsafe fn construct_at(p: *mut u8, kind: Kind, alloc: *const u8) {
    // SAFETY: same contract. The offsets are those of the address points in each vtable.
    unsafe {
        match kind {
            Kind::Int => {
                let vt = array_integer::rtti::VTABLE.as_ptr().cast::<u8>();
                let (node, parent) = (L::ArrayInteger_VT_NODE, L::ArrayInteger_VT_PARENT);
                array_first(p, vt, node, parent, L::ArrayInteger_VT_PAYLOAD, alloc);
            }
            Kind::IntNull => {
                let vt = (&raw const ARRAY_INT_NULL_VTABLE).cast::<u8>();
                let (node, parent) = (L::ArrayIntNull_VT_NODE, L::ArrayIntNull_VT_PARENT);
                array_first(p, vt, node, parent, L::ArrayIntNull_VT_PAYLOAD, alloc);
            }
            Kind::BoolNull => array_first(p, (&raw const ARRAY_BOOL_NULL_VTABLE).cast(), 0x10, 0x68, 0x98, alloc),
            Kind::Ref => {
                let vt = (&raw const ARRAY_REF_VTABLE).cast::<u8>();
                construct_array_at(p, vt.add(L::ArrayRef_VT_NODE), vt.add(L::ArrayRef_VT_PARENT), alloc);
            }
            Kind::Float => basic(p, (&raw const BASIC_ARRAY_FLOAT_VTABLE).cast(), alloc),
            Kind::Double => basic(p, (&raw const BASIC_ARRAY_DOUBLE_VTABLE).cast(), alloc),
            Kind::Key => payload_first(p, (&raw const ARRAY_KEY_VTABLE).cast(), 0x58, 0x98, alloc),
            Kind::Backlink => payload_first(p, (&raw const ARRAY_BACKLINK_VTABLE).cast(), 0x58, 0x98, alloc),
            Kind::TypedLink => payload_first(p, super::typed_link_vtable(), 0x58, 0x98, alloc),
            Kind::Decimal => payload_first(p, array_decimal128::VTABLE.as_ptr().cast(), 0x60, 0xa0, alloc),
            Kind::ObjectIdNull => object_id::null_ctor_complete(p, alloc),
            Kind::UuidNull => uuid::null_ctor_complete(p, alloc),
            Kind::String => array_string::ctor_c1(p, alloc),
            Kind::Binary => array_binary::ctor_c1(p, alloc),
            Kind::Mixed => array_mixed::ctor_complete(p, alloc),
            Kind::Timestamp => array_timestamp::ctor_complete(p, alloc),
        }
    }
}

/// Constructs the leaf accessor `kind` at `p` as a base of a derived class. `vtable` is the vtable
/// of that class for this base, which has the layout of the vtable of the accessor.
///
/// # Safety
/// As for [`construct_at`]. The vtable must be right for the class. `kind` must not be a
/// [`Kind::Ref`], which no class derives from.
pub(crate) unsafe fn construct_base_at(p: *mut u8, kind: Kind, vtable: *const u8, alloc: *const u8) {
    // SAFETY: same contract. The offsets are those of the address points in each vtable.
    unsafe {
        match kind {
            Kind::Int | Kind::IntNull | Kind::BoolNull => array_first(p, vtable, 0x10, 0x68, 0x98, alloc),
            Kind::Float | Kind::Double => basic(p, vtable, alloc),
            Kind::Key | Kind::TypedLink | Kind::Backlink => payload_first(p, vtable, 0x58, 0x98, alloc),
            Kind::Decimal | Kind::ObjectIdNull | Kind::UuidNull => payload_first(p, vtable, 0x60, 0xa0, alloc),
            Kind::Timestamp | Kind::Mixed => {
                if kind == Kind::Mixed {
                    array_mixed::ctor_base(p, alloc);
                } else {
                    array_timestamp::ctor_base(p, alloc);
                }
                let this = p.cast::<PayloadFirst>();
                (*this).payload_vptr = vtable.add(0x10);
                (*this).array.set_vptrs(vtable.add(0x58), vtable.add(0x98));
            }
            Kind::String | Kind::Binary => {
                if kind == Kind::String {
                    array_string::ctor_c2(p, alloc);
                } else {
                    array_binary::ctor_c2(p, alloc);
                }
                p.cast::<*const u8>().write(vtable.add(0x10));
            }
            Kind::Ref => unreachable!("no class derives from ArrayRef"),
        }
    }
}

impl Drop for LeafBuf {
    fn drop(&mut self) {
        let p = self.buf.as_mut_ptr().cast::<u8>();
        // SAFETY: there is an accessor of this class, in the place where it was constructed, and
        // nothing uses it after this.
        unsafe {
            match self.kind {
                Some(Kind::String) => array_string::rtti::dtor_d1(p),
                Some(Kind::Binary) => array_binary::blob_classes::dtor_d1(p),
                Some(Kind::Mixed) => array_mixed_d1(p),
                Some(Kind::Timestamp) => array_timestamp_d1(p),
                _ => {}
            }
        }
    }
}

/// A class with the bases `Array` and `ArrayPayload`, and no members.
#[repr(C)]
struct ArrayFirst {
    array: Array,
    payload_vptr: *const u8,
}
const _: () = assert!(size_of::<ArrayFirst>() == L::ArrayInteger_SIZE);
const _: () = assert!(offset_of!(ArrayFirst, payload_vptr) == L::Array_SIZE);

/// Constructs an [`ArrayFirst`] at `p`. `node`, `parent` and `payload` are the offsets in `vtable`
/// of the address points for `Node`, `ArrayParent` and `ArrayPayload`.
///
/// # Safety
/// As for [`construct_at`]. The offsets must be right for the vtable.
pub(crate) unsafe fn array_first(
    p: *mut u8,
    vtable: *const u8,
    node: usize,
    parent: usize,
    payload: usize,
    alloc: *const u8,
) {
    let this = p.cast::<ArrayFirst>();
    // SAFETY: same contract.
    unsafe {
        construct_array_at((&raw mut (*this).array).cast(), vtable.add(node), vtable.add(parent), alloc);
        (*this).payload_vptr = vtable.add(payload);
    }
}

/// A class with the bases `ArrayPayload` and `Array`, and no members.
#[repr(C)]
struct PayloadFirst {
    payload_vptr: *const u8,
    array: Array,
}
const _: () = assert!(size_of::<PayloadFirst>() == L::ArrayKey_SIZE);
const _: () = assert!(offset_of!(PayloadFirst, array) == 8);

/// Constructs a [`PayloadFirst`] at `p`. `array` and `parent` are the offsets in `vtable` of the
/// address points for `Node` and `ArrayParent`.
///
/// # Safety
/// As for [`construct_at`]. The offsets must be right for the vtable.
pub(crate) unsafe fn payload_first(p: *mut u8, vtable: *const u8, array: usize, parent: usize, alloc: *const u8) {
    let this = p.cast::<PayloadFirst>();
    // SAFETY: same contract.
    unsafe {
        (*this).payload_vptr = vtable.add(0x10);
        construct_array_at((&raw mut (*this).array).cast(), vtable.add(array), vtable.add(parent), alloc);
    }
}

/// Constructs a `BasicArray<T>` at `p`: a `Node`, then an `ArrayPayload`.
///
/// # Safety
/// As for [`construct_at`]. The vtable must be that of the class.
unsafe fn basic(p: *mut u8, vtable: *const u8, alloc: *const u8) {
    // SAFETY: same contract. Zero is a valid value for every field.
    unsafe {
        ptr::write_bytes(p, 0, L::Node_SIZE + size_of::<*const u8>());
        p.cast::<*const u8>().write(vtable.add(0x10));
        p.add(L::Node_SIZE).cast::<*const u8>().write(vtable.add(0x58));
        p.add(L::Array_m_alloc).cast::<*const u8>().write(alloc);
    }
}

/// A leaf accessor of the class for `kind`, which is valid during `'a`, as is its allocator. Its
/// parent is null or valid, and holds a ref to a leaf of this class. If the accessor is attached,
/// its node is such a leaf. Methods that read or change elements need it to be attached.
#[derive(Clone, Copy)]
pub(crate) struct Leaf<'a> {
    p: *mut u8,
    kind: Kind,
    accessor: PhantomData<&'a LeafBuf>,
}

/// The value for null in an `ArrayBoolNull`.
const BOOL_NULL: i64 = 3;
static EMPTY: u8 = 0;

fn default_string(nullable: bool) -> StringData {
    if nullable {
        StringData::NULL
    } else {
        StringData { data: &EMPTY, size: 0 }
    }
}

fn default_binary(nullable: bool) -> BinaryData {
    if nullable {
        BinaryData::NULL
    } else {
        BinaryData { data: &EMPTY, size: 0 }
    }
}

impl<'a> Leaf<'a> {
    /// # Safety
    /// `p` and `kind` must be as this type says.
    pub(crate) unsafe fn from_ptr(p: *mut u8, kind: Kind) -> Self {
        Leaf { p, kind, accessor: PhantomData }
    }

    pub(crate) fn as_ptr(self) -> *mut u8 {
        self.p
    }

    pub(crate) fn kind(self) -> Kind {
        self.kind
    }

    /// The `Array` or `Node` base, or the first array in the accessor. It is null for a string or
    /// binary leaf that was never attached.
    pub(crate) fn base(self) -> ArrayPtr {
        match self.kind {
            Kind::Int | Kind::IntNull | Kind::BoolNull | Kind::Ref | Kind::Float | Kind::Double => ArrayPtr(self.p),
            // SAFETY: an accessor of this class has this field.
            Kind::String => ArrayPtr(unsafe { self.p.add(L::ArrayString_m_arr).cast::<*mut u8>().read() }),
            // SAFETY: an accessor of this class has this field.
            Kind::Binary => ArrayPtr(unsafe { self.p.add(L::ArrayBinary_m_arr).cast::<*mut u8>().read() }),
            // SAFETY: the array comes after the vptr of the `ArrayPayload`.
            _ => ArrayPtr(unsafe { self.p.add(size_of::<usize>()) }),
        }
    }

    /// The array of [`base`](Self::base), which a `BasicArray<T>` does not have.
    pub(crate) fn array(self) -> &'a ArrayCell {
        let array = self.base().0;
        assert!(!array.is_null() && !matches!(self.kind, Kind::Float | Kind::Double));
        // SAFETY: the array is valid during 'a.
        unsafe { &*array.cast::<ArrayCell>() }
    }

    /// The accessor of a [`Kind::Float`] leaf.
    pub(crate) fn floats(self) -> BasicArray<'a, f32> {
        assert!(self.kind == Kind::Float);
        // SAFETY: this is the class of the accessor.
        unsafe { BasicArray::from_ptr(self.p) }
    }

    /// The accessor of a [`Kind::Double`] leaf.
    pub(crate) fn doubles(self) -> BasicArray<'a, f64> {
        assert!(self.kind == Kind::Double);
        // SAFETY: this is the class of the accessor.
        unsafe { BasicArray::from_ptr(self.p) }
    }

    /// The accessor of a [`Kind::IntNull`] leaf.
    pub(crate) fn nullable_ints(self) -> NullableInts {
        assert!(self.kind == Kind::IntNull);
        NullableInts::new(self.p)
    }

    /// The seconds and the nanoseconds of a [`Kind::Timestamp`] leaf.
    pub(crate) fn timestamps(self) -> (NullableInts, ArrayPtr) {
        assert!(self.kind == Kind::Timestamp);
        // SAFETY: an accessor of this class has these fields.
        unsafe {
            let nanoseconds = ArrayPtr(self.p.add(L::ArrayTimestamp_m_nanoseconds));
            (NullableInts::new(self.p.add(L::ArrayTimestamp_m_seconds)), nanoseconds)
        }
    }

    pub(crate) fn is_attached(self) -> bool {
        let base = self.base();
        // SAFETY: the array is valid.
        !base.0.is_null() && unsafe { base.is_attached() }
    }

    fn allocator(self) -> *const u8 {
        // SAFETY: an accessor of this class has this field.
        unsafe {
            match self.kind {
                Kind::String => self.p.add(L::ArrayString_m_alloc).cast::<*const u8>().read(),
                Kind::Binary => self.p.add(L::ArrayBinary_m_alloc).cast::<*const u8>().read(),
                _ => self.base().alloc_ptr(),
            }
        }
    }

    /// `arr.size()`
    pub(crate) fn len(self) -> usize {
        assert!(self.is_attached());
        // SAFETY: the accessor is attached and of this class.
        unsafe {
            match self.kind {
                Kind::IntNull => self.nullable_ints().size(),
                Kind::String => array_string::size(self.p),
                Kind::Binary => array_binary::size(self.p),
                Kind::Mixed => ArrayPtr(self.p.add(L::ArrayMixed_m_composite)).size(),
                Kind::Timestamp => self.timestamps().0.size(),
                Kind::ObjectIdNull => object_id::size(self.p),
                Kind::UuidNull => uuid::size(self.p),
                Kind::TypedLink => self.base().size() / 2,
                _ => self.base().size(),
            }
        }
    }

    /// `arr.set_parent(parent, ndx)`
    ///
    /// # Safety
    /// `parent` must be null, or an `ArrayParent` that outlives the use of it by the accessor, with
    /// the ref of a leaf of this class at `ndx`, or room for one.
    pub(crate) unsafe fn set_parent(self, parent: *mut u8, ndx: usize) {
        // SAFETY: same contract.
        unsafe { self.base().set_parent(parent, ndx) };
    }

    /// `arr.update_parent()`
    pub(crate) fn update_parent(self) {
        assert!(self.is_attached());
        // SAFETY: the parent is null or valid.
        unsafe { self.base().update_parent() }; // Throws
    }

    /// `arr.init_from_ref(ref)`
    ///
    /// # Safety
    /// `ref` must be that of a leaf of this class in the allocator of the accessor.
    pub(crate) unsafe fn init_from_ref(self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe {
            let mem = || MemRef { addr: translate(self.allocator(), r#ref), r#ref };
            match self.kind {
                Kind::IntNull => array_integer::init_from_ref(self.p, r#ref),
                Kind::Float => self.floats().init_from_mem(mem()),
                Kind::Double => self.doubles().init_from_mem(mem()),
                Kind::String => array_string::init_from_ref(self.p, r#ref),
                Kind::Binary => array_binary::init_from_ref(self.p, r#ref),
                Kind::Mixed => array_mixed::init_from_mem(self.p, mem()),
                Kind::Timestamp => array_timestamp::init_from_mem(self.p, mem()),
                _ => self.base().init_from_ref(r#ref),
            }
        }
    }

    /// `arr.init_from_mem(mem)`
    ///
    /// # Safety
    /// `mem` must be a leaf of this class in the allocator of the accessor.
    pub(crate) unsafe fn init_from_mem(self, mem: MemRef) {
        // SAFETY: same contract.
        unsafe {
            match self.kind {
                Kind::IntNull => array_integer::init_from_mem(self.p, mem),
                Kind::Float => self.floats().init_from_mem(mem),
                Kind::Double => self.doubles().init_from_mem(mem),
                Kind::String => array_string::init_from_mem(self.p, mem),
                Kind::Binary => array_binary::init_from_mem(self.p, mem),
                Kind::Mixed => array_mixed::init_from_mem(self.p, mem),
                Kind::Timestamp => array_timestamp::init_from_mem(self.p, mem),
                _ => self.base().init_from_mem(mem),
            }
        }
    }

    /// `arr.init_from_parent()`
    ///
    /// # Safety
    /// There must be a parent.
    pub(crate) unsafe fn init_from_parent(self) {
        // SAFETY: same contract. The parent holds a ref to a leaf of this class.
        unsafe {
            match self.kind {
                Kind::IntNull => array_integer::init_from_parent(self.p),
                Kind::String => array_string::init_from_parent(self.p),
                Kind::Binary => array_binary::init_from_parent(self.p),
                _ => self.init_from_ref(self.base().get_ref_from_parent()),
            }
        }
    }

    /// `set_spec<T>(arr, col_ndx)`: only `ArrayString` has a spec.
    ///
    /// # Safety
    /// `tree` must be the `ClusterTree` of the table that has this column, and outlive the use of
    /// the accessor.
    pub(crate) unsafe fn set_spec(self, tree: *const u8, col_ndx: u32) {
        if self.kind == Kind::String {
            // SAFETY: same contract.
            unsafe { crate::cluster_tree::tree_set_spec(tree, self.p, col_ndx) };
        }
    }

    /// `arr.create()`: attaches the accessor to a new leaf with no elements.
    pub(crate) fn create(self) {
        let normal = L::NodeHeader_type_Normal;
        // SAFETY: the accessor is of this class and has a valid allocator.
        unsafe {
            match self.kind {
                Kind::Int | Kind::BoolNull | Kind::Key | Kind::TypedLink => self.base().create(normal, false), // Throws
                Kind::Backlink | Kind::Ref => self.base().create(L::NodeHeader_type_HasRefs, false), // Throws
                Kind::IntNull => {
                    let mem = array_integer::create_array(normal, 0, 0, self.allocator()); // Throws
                    array_integer::init_from_mem(self.p, mem);
                }
                Kind::Float => self.floats().create(), // Throws
                Kind::Double => self.doubles().create(), // Throws
                Kind::Decimal | Kind::ObjectIdNull | Kind::UuidNull => {
                    let wtype = L::NodeHeader_wtype_Multiply;
                    let mem = create_static(normal, false, wtype, 0, 0, self.allocator()); // Throws
                    self.base().init_from_mem(mem);
                }
                Kind::String => array_string::create(self.p), // Throws
                Kind::Binary => array_binary::create(self.p), // Throws
                Kind::Mixed => array_mixed::create(self.p), // Throws
                Kind::Timestamp => array_timestamp::create(self.p), // Throws
            }
        }
    }

    /// `arr.get_ref()`
    pub(crate) fn get_ref(self) -> usize {
        assert!(self.is_attached());
        // SAFETY: the array is valid.
        unsafe { self.base().r#ref() }
    }

    /// `arr.insert(ndx, value.is_null() ? T::default_value(nullable) : value.get<U>())`
    /// (`do_insert_row<T>`). A `Kind::Backlink` or `Kind::Ref` leaf gets 0.
    ///
    /// # Safety
    /// A value that is not null must be of the type for this class, which must not be `Mixed`,
    /// `Key` or `TypedLink`. The data of a string or a binary must be readable.
    pub(crate) unsafe fn insert_value(self, ndx: usize, value: &Mixed, nullable: bool) {
        if value.is_null() {
            return self.insert_default(ndx, nullable); // Throws
        }
        assert!(ndx <= self.len());
        let [a, b] = value.w;
        // SAFETY: same contract. The accessor is attached and has at least `ndx` elements.
        unsafe {
            match self.kind {
                Kind::Int => self.base().insert(ndx, a as i64), // Throws
                Kind::IntNull => self.nullable_ints().insert(ndx, Some(a as i64)), // Throws
                Kind::BoolNull => self.base().insert(ndx, i64::from(a as u8 != 0)), // Throws
                Kind::Float => self.floats().insert(ndx, f32::from_bits(a as u32)), // Throws
                Kind::Double => self.doubles().insert(ndx, f64::from_bits(a)), // Throws
                Kind::String => {
                    array_string::insert(self.p, ndx, StringData { data: a as *const u8, size: b as usize }) // Throws
                }
                Kind::Binary => {
                    array_binary::insert(self.p, ndx, BinaryData { data: a as *const u8, size: b as usize }) // Throws
                }
                Kind::Timestamp => {
                    let is_null = (b >> 32) as u8 != 0;
                    let value = Timestamp { seconds: a as i64, nanoseconds: b as i32, is_null };
                    array_timestamp::insert(self.p, ndx, value) // Throws
                }
                Kind::Decimal => array_decimal128::insert(self.p, ndx, Decimal128 { w: [a, b] }), // Throws
                Kind::ObjectIdNull => {
                    let bytes = value.payload_bytes().first_chunk::<12>().copied();
                    object_id::null_insert(self.p, ndx, &Opt::from(bytes)) // Throws
                }
                Kind::UuidNull => uuid::null_insert(self.p, ndx, &Opt::from(Some(value.payload_bytes()))), // Throws
                Kind::Backlink | Kind::Ref => self.base().insert(ndx, 0), // Throws
                Kind::Mixed | Kind::Key | Kind::TypedLink => unreachable!(),
            }
        }
    }

    /// `arr.set(ndx, value.get<U>())`, or `arr.set_null(ndx)` for null.
    ///
    /// # Safety
    /// As for [`insert_value`](Self::insert_value). This must not be a leaf of backlinks or refs. Null
    /// must be a value that the class has.
    pub(crate) unsafe fn set_value(self, ndx: usize, value: &Mixed) {
        assert!(ndx < self.len());
        let is_null = value.is_null();
        let [a, b] = value.w;
        // SAFETY: same contract. The accessor is attached and has the element.
        unsafe {
            match self.kind {
                Kind::Int if !is_null => self.array().set(ndx, a as i64), // Throws
                Kind::IntNull => self.nullable_ints().set(ndx, (!is_null).then_some(a as i64)), // Throws
                Kind::BoolNull => {
                    self.array().set(ndx, if is_null { BOOL_NULL } else { i64::from(a as u8 != 0) }); // Throws
                }
                Kind::Float => {
                    self.floats().set_nullable(ndx, (!is_null).then_some(f32::from_bits(a as u32))); // Throws
                }
                Kind::Double => self.doubles().set_nullable(ndx, (!is_null).then_some(f64::from_bits(a))), // Throws
                Kind::String => {
                    let text = StringData { data: a as *const u8, size: b as usize };
                    array_string::set(self.p, ndx, if is_null { StringData::NULL } else { text }) // Throws
                }
                Kind::Binary => {
                    let data = BinaryData { data: a as *const u8, size: b as usize };
                    array_binary::set(self.p, ndx, if is_null { BinaryData::NULL } else { data }) // Throws
                }
                Kind::Timestamp if is_null => self.timestamps().0.set(ndx, None), // Throws
                Kind::Timestamp => {
                    let value = Timestamp { seconds: a as i64, nanoseconds: b as i32, is_null: false };
                    array_timestamp::set(self.p, ndx, value) // Throws
                }
                Kind::Decimal => {
                    let value = if is_null { Decimal128::null() } else { Decimal128 { w: [a, b] } };
                    array_decimal128::set(self.p, ndx, value) // Throws
                }
                Kind::ObjectIdNull if is_null => object_id::null_set_null(self.p, ndx), // Throws
                Kind::ObjectIdNull => {
                    let bytes = value.payload_bytes();
                    object_id::set(self.p, ndx, bytes.first_chunk::<12>().expect("there are 16 bytes")) // Throws
                }
                Kind::UuidNull if is_null => uuid::null_set_null(self.p, ndx), // Throws
                Kind::UuidNull => uuid::set(self.p, ndx, &value.payload_bytes()), // Throws
                Kind::Int | Kind::Mixed | Kind::Key | Kind::TypedLink | Kind::Backlink | Kind::Ref => unreachable!(),
            }
        }
    }

    /// `ArrayMixed::get(ndx)`. The data of a string or a binary is in the leaf.
    pub(crate) fn get_mixed(self, ndx: usize) -> Mixed {
        self.check_element(Kind::Mixed, ndx);
        let mut value = Mixed::NULL;
        // SAFETY: the accessor is attached, of this class and has the element.
        unsafe { array_mixed::get(&mut value, self.p, ndx) };
        value
    }

    /// `ArrayMixed::set(ndx, value)`
    ///
    /// # Safety
    /// The data of a string or a binary must be readable. A collection must have the ref of one, or 0.
    pub(crate) unsafe fn set_mixed(self, ndx: usize, value: Mixed) {
        self.check_element(Kind::Mixed, ndx);
        // SAFETY: same contract. The rest is as in `get_mixed`.
        unsafe { array_mixed::set(self.p, ndx, value) } // Throws
    }

    /// `ArrayMixed::set_key(ndx, key)`: the key of a nested collection.
    pub(crate) fn set_key(self, ndx: usize, key: i64) {
        self.check_element(Kind::Mixed, ndx);
        // SAFETY: as in `get_mixed`.
        unsafe { array_mixed::set_key(self.p, ndx, key) } // Throws
    }

    /// `ArrayBacklink::get_backlink_count(ndx)`
    pub(crate) fn backlink_count(self, ndx: usize) -> usize {
        self.check_element(Kind::Backlink, ndx);
        // SAFETY: as in `get_mixed`.
        unsafe { array_backlink::get_backlink_count(self.p, ndx) }
    }

    /// `ArrayBacklink::get_backlink(ndx, index)`
    pub(crate) fn backlink(self, ndx: usize, index: usize) -> i64 {
        assert!(index < self.backlink_count(ndx));
        // SAFETY: as in `get_mixed`. There is a backlink at the index.
        unsafe { array_backlink::get_backlink(self.p, ndx, index) } // Throws
    }

    /// `ArrayBacklink::add(ndx, key)`
    pub(crate) fn add_backlink(self, ndx: usize, key: i64) {
        self.check_element(Kind::Backlink, ndx);
        // SAFETY: as in `get_mixed`.
        unsafe { array_backlink::add(self.p, ndx, key) } // Throws
    }

    /// `ArrayBacklink::remove(ndx, key)`: whether this was the last backlink.
    pub(crate) fn remove_backlink(self, ndx: usize, key: i64) -> bool {
        self.check_element(Kind::Backlink, ndx);
        // SAFETY: as in `get_mixed`.
        unsafe { array_backlink::remove(self.p, ndx, key) } // Throws
    }

    /// Panics if the class is another one, or there is no such element.
    fn check_element(self, kind: Kind, ndx: usize) {
        assert!(self.kind == kind && ndx < self.len());
    }

    /// `arr.insert(ndx, T::default_value(nullable))`: null, or zero, false or empty.
    fn insert_default(self, ndx: usize, nullable: bool) {
        assert!(ndx <= self.len());
        // SAFETY: the accessor is attached, of this class and has at least `ndx` elements.
        unsafe {
            match self.kind {
                Kind::Int | Kind::Key | Kind::Backlink | Kind::Ref => self.base().insert(ndx, 0), // Throws
                Kind::IntNull => self.nullable_ints().insert(ndx, (!nullable).then_some(0)), // Throws
                Kind::BoolNull => self.base().insert(ndx, if nullable { BOOL_NULL } else { 0 }), // Throws
                Kind::Float => self.floats().insert_nullable(ndx, (!nullable).then_some(0.0)), // Throws
                Kind::Double => self.doubles().insert_nullable(ndx, (!nullable).then_some(0.0)), // Throws
                Kind::String => array_string::insert(self.p, ndx, default_string(nullable)), // Throws
                Kind::Binary => array_binary::insert(self.p, ndx, default_binary(nullable)), // Throws
                Kind::Mixed => array_mixed::insert(self.p, ndx, Mixed::NULL), // Throws
                Kind::Timestamp => {
                    let value = Timestamp { seconds: 0, nanoseconds: 0, is_null: nullable };
                    array_timestamp::insert(self.p, ndx, value) // Throws
                }
                Kind::Decimal => {
                    let value = if nullable { Decimal128::null() } else { Decimal128::from_int(0) };
                    array_decimal128::insert(self.p, ndx, value) // Throws
                }
                Kind::ObjectIdNull => {
                    object_id::null_insert(self.p, ndx, &Opt::from((!nullable).then_some([0; 12]))) // Throws
                }
                Kind::UuidNull => {
                    uuid::null_insert(self.p, ndx, &Opt::from((!nullable).then_some([0; 16]))) // Throws
                }
                Kind::TypedLink => {
                    self.base().insert(2 * ndx, 0); // Throws
                    self.base().insert(2 * ndx + 1, 0); // Throws
                }
            }
        }
    }

    /// `arr.add(T::default_value(nullable))` (`do_insert_column<T>`).
    pub(crate) fn add_default(self, nullable: bool) {
        let len = self.len();
        // SAFETY: the accessor is attached and of this class.
        unsafe {
            match self.kind {
                Kind::String => array_string::add(self.p, default_string(nullable)), // Throws
                Kind::Binary => array_binary::add(self.p, default_binary(nullable)), // Throws
                Kind::Mixed => array_mixed::add(self.p, Mixed::NULL), // Throws
                _ => self.insert_default(len, nullable), // Throws
            }
        }
    }

    /// `values.erase(ndx)` (`do_erase<T>`).
    pub(crate) fn erase(self, ndx: usize) {
        assert!(ndx < self.len());
        // SAFETY: the accessor is attached, of this class and has this element.
        unsafe {
            match self.kind {
                Kind::Int | Kind::BoolNull | Kind::Key | Kind::Ref => self.base().erase(ndx), // Throws
                Kind::IntNull => self.base().erase(ndx + 1), // Throws
                Kind::Float => self.floats().remove(ndx), // Throws
                Kind::Double => self.doubles().remove(ndx), // Throws
                Kind::String => array_string::erase(self.p, ndx), // Throws
                Kind::Binary => array_binary::erase(self.p, ndx), // Throws
                Kind::Mixed => array_mixed::erase(self.p, ndx), // Throws
                Kind::Timestamp => {
                    let (seconds, nanoseconds) = self.timestamps();
                    seconds.0.erase(ndx + 1); // Throws
                    nanoseconds.erase(ndx); // Throws
                }
                Kind::Decimal => array_decimal128::erase(self.p, ndx), // Throws
                Kind::ObjectIdNull => object_id::erase(self.p, ndx), // Throws
                Kind::UuidNull => uuid::erase(self.p, ndx), // Throws
                Kind::TypedLink => self.base().erase_range(2 * ndx, 2 * ndx + 2), // Throws
                Kind::Backlink => array_backlink::erase(self.p, ndx), // Throws
            }
        }
    }

    /// `arr.clear()`, which keeps the null value of nullable integers.
    pub(crate) fn clear(self) {
        assert!(self.is_attached());
        // SAFETY: the accessor is attached and of this class.
        unsafe {
            match self.kind {
                Kind::IntNull => {
                    self.array().truncate(0); // Throws
                    self.array().push(0); // Throws
                }
                Kind::Float => self.floats().truncate(0), // Throws
                Kind::Double => self.doubles().truncate(0), // Throws
                Kind::String => array_string::clear(self.p), // Throws
                Kind::Binary => array_binary::clear(self.p), // Throws
                Kind::Mixed => array_mixed::clear(self.p), // Throws
                Kind::Timestamp => {
                    let (seconds, nanoseconds) = self.timestamps();
                    seconds.0.truncate(0); // Throws
                    seconds.0.add(0); // Throws
                    nanoseconds.truncate(0); // Throws
                }
                _ => self.array().truncate(0), // Throws
            }
        }
    }

    /// `src.move(dst, ndx)` (`do_move<T>`): moves the elements from `ndx` to the end of `dst`.
    pub(crate) fn move_to(self, dst: Leaf, ndx: usize) {
        assert!(ndx <= self.len() && self.p != dst.p && self.kind == dst.kind && dst.is_attached());
        let (from, to) = (self.base().0, dst.base().0);
        // SAFETY: the accessors are attached and of this class, and this has at least `ndx`
        // elements.
        unsafe {
            match self.kind {
                Kind::Int | Kind::BoolNull | Kind::Key | Kind::Backlink | Kind::Ref => {
                    crate::array::move_to(from, to, ndx) // Throws
                }
                Kind::TypedLink => crate::array::move_to(from, to, 2 * ndx), // Throws
                Kind::IntNull => array_integer::r#move(self.p, dst.p, ndx), // Throws
                Kind::Float => self.floats().move_to(dst.floats(), ndx), // Throws
                Kind::Double => self.doubles().move_to(dst.doubles(), ndx), // Throws
                Kind::String => array_string::r#move(self.p, dst.p, ndx), // Throws
                Kind::Binary => array_binary::r#move(self.p, dst.p, ndx), // Throws
                Kind::Mixed => array_mixed::move_(self.p, dst.p, ndx), // Throws
                Kind::Timestamp => {
                    let (from, to) = (self.timestamps(), dst.timestamps());
                    array_integer::r#move(from.0 .0 .0, to.0 .0 .0, ndx); // Throws
                    crate::array::move_to(from.1 .0, to.1 .0, ndx); // Throws
                }
                Kind::Decimal => array_decimal128::move_(self.p, dst.p, ndx), // Throws
                Kind::ObjectIdNull => object_id::move_(self.p, dst.p, ndx), // Throws
                Kind::UuidNull => uuid::move_(self.p, dst.p, ndx), // Throws
            }
        }
    }
}
