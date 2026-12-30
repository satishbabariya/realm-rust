//! Leaf column accessors built on the Rust stack, the way `cluster.cpp` builds
//! `T arr(m_alloc);` for each column type in `do_create`, `do_insert_row`,
//! `do_insert_column`, `do_move`, `do_erase` and `dump_objects`.
//!
//! An accessor has the size of the C++ class, because the query code has them in objects with C++
//! layouts, but no vtables: [`Leaf`] selects the functions by the [`Kind`]. It is never moved. Composite
//! leaves (`ArrayString`, `ArrayBinary`, `ArrayMixed`, `ArrayTimestamp`) have constructors and
//! destructors of their own.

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
use crate::cluster_tree::ClusterTree;
use crate::types::{data_type, BinaryData, Mixed, StringData, Timestamp};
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
    /// A bool that is not null, which a cluster itself reads as [`Kind::BoolNull`].
    Bool,
    /// An `ObjectId` that is not null, which a cluster itself reads as [`Kind::ObjectIdNull`].
    ObjectId,
    /// A `UUID` that is not null, which a cluster itself reads as [`Kind::UuidNull`].
    Uuid,
}

impl Kind {
    /// `sizeof` the class.
    pub(crate) const fn size(self) -> usize {
        match self {
            Kind::Int | Kind::IntNull | Kind::Bool | Kind::BoolNull => size_of::<ArrayFirst>(),
            Kind::Float | Kind::Double => L::Node_SIZE + size_of::<*const u8>(),
            Kind::String => L::ArrayString_SIZE,
            Kind::Binary => L::ArrayBinary_SIZE,
            Kind::Mixed => L::ArrayMixed_SIZE,
            Kind::Timestamp => L::ArrayTimestamp_SIZE,
            Kind::Ref => L::Array_SIZE,
            Kind::Decimal
            | Kind::ObjectId
            | Kind::ObjectIdNull
            | Kind::Uuid | Kind::UuidNull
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

    /// The accessor, if there is one.
    pub(crate) fn leaf(&self) -> Option<Leaf<'_>> {
        // SAFETY: this is the class of the accessor.
        self.kind.map(|kind| unsafe { Leaf::from_ptr(self.buf.as_ptr().cast_mut().cast(), kind) })
    }
}

/// Placement-construct the leaf accessor `kind` at `p` (`new (p) T(alloc)`).
///
/// # Safety
/// `p` must be writable, aligned to 8 bytes and have room for the class. `alloc` must be a valid
/// allocator that outlives the accessor.
pub(crate) unsafe fn construct_at(p: *mut u8, kind: Kind, alloc: *const u8) {
    // SAFETY: same contract.
    unsafe {
        match kind {
            Kind::Int | Kind::IntNull | Kind::Bool | Kind::BoolNull => {
                (&raw mut (*p.cast::<ArrayFirst>())._payload_vptr).write(0);
                construct_array_at(p, alloc);
            }
            Kind::Ref => construct_array_at(p, alloc),
            Kind::Float | Kind::Double => {
                ptr::write_bytes(p, 0, kind.size());
                p.add(L::Array_m_alloc).cast::<*const u8>().write(alloc);
            }
            Kind::Key
            | Kind::Backlink
            | Kind::TypedLink
            | Kind::Decimal
            | Kind::ObjectId
            | Kind::ObjectIdNull
            | Kind::Uuid
            | Kind::UuidNull => {
                let this = p.cast::<PayloadFirst>();
                (&raw mut (*this)._payload_vptr).write(0);
                construct_array_at((&raw mut (*this).array).cast(), alloc);
            }
            Kind::String => array_string::ctor_c1(p, alloc),
            Kind::Binary => array_binary::ctor_c1(p, alloc),
            Kind::Mixed => array_mixed::ctor_complete(p, alloc),
            Kind::Timestamp => array_timestamp::ctor_complete(p, alloc),
        }
    }
}

/// Destroys the leaf accessor `kind` at `p`. Only strings own something: the values of an enum column.
/// The strings of an `ArrayMixed` are never in one.
///
/// # Safety
/// There must be such an accessor, which is not used again.
pub(crate) unsafe fn destroy_at(p: *mut u8, kind: Kind) {
    if kind == Kind::String {
        // SAFETY: same contract.
        unsafe { array_string::drop_in_place(p) }
    }
}

impl Drop for LeafBuf {
    fn drop(&mut self) {
        if let Some(kind) = self.kind {
            // SAFETY: there is an accessor of this class, in the place where it was constructed, and
            // nothing uses it after this.
            unsafe { destroy_at(self.buf.as_mut_ptr().cast(), kind) }
        }
    }
}

/// A class with the bases `Array` and `ArrayPayload`, and no members.
#[repr(C)]
struct ArrayFirst {
    array: Array,
    /// The vptr of `ArrayPayload` in C++.
    _payload_vptr: usize,
}
const _: () = assert!(size_of::<ArrayFirst>() == L::ArrayInteger_SIZE);
const _: () = assert!(offset_of!(ArrayFirst, _payload_vptr) == L::Array_SIZE);

/// A class with the bases `ArrayPayload` and `Array`, and no members.
#[repr(C)]
struct PayloadFirst {
    /// The vptr of `ArrayPayload` in C++.
    _payload_vptr: usize,
    array: Array,
}
const _: () = assert!(size_of::<PayloadFirst>() == L::ArrayKey_SIZE);
const _: () = assert!(offset_of!(PayloadFirst, array) == 8);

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
            Kind::Int | Kind::IntNull | Kind::Bool | Kind::BoolNull | Kind::Ref | Kind::Float | Kind::Double => ArrayPtr(self.p),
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
                Kind::ObjectId | Kind::ObjectIdNull => object_id::size(self.p),
                Kind::Uuid | Kind::UuidNull => uuid::size(self.p),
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
    /// `tree` must be that of the table that has this column, and outlive the use of the accessor.
    pub(crate) unsafe fn set_spec(self, tree: &ClusterTree, col_ndx: usize) {
        if self.kind == Kind::String {
            // SAFETY: same contract.
            unsafe { tree.set_spec(self.p, col_ndx) }; // Throws
        }
    }

    /// `arr.create()`: attaches the accessor to a new leaf with no elements.
    pub(crate) fn create(self) {
        let normal = L::NodeHeader_type_Normal;
        // SAFETY: the accessor is of this class and has a valid allocator.
        unsafe {
            match self.kind {
                Kind::Int | Kind::Bool | Kind::BoolNull | Kind::Key | Kind::TypedLink => self.base().create(normal, false), // Throws
                Kind::Backlink | Kind::Ref => self.base().create(L::NodeHeader_type_HasRefs, false), // Throws
                Kind::IntNull => {
                    let mem = array_integer::create_array(normal, 0, 0, self.allocator()); // Throws
                    array_integer::init_from_mem(self.p, mem);
                }
                Kind::Float => self.floats().create(), // Throws
                Kind::Double => self.doubles().create(), // Throws
                Kind::Decimal | Kind::ObjectId | Kind::ObjectIdNull | Kind::Uuid | Kind::UuidNull => {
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
                Kind::Bool | Kind::BoolNull => self.base().insert(ndx, i64::from(a as u8 != 0)), // Throws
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
                Kind::ObjectId | Kind::ObjectIdNull => {
                    let bytes = value.payload_bytes().first_chunk::<12>().copied();
                    object_id::null_insert(self.p, ndx, &Opt::from(bytes)) // Throws
                }
                Kind::Uuid | Kind::UuidNull => uuid::null_insert(self.p, ndx, &Opt::from(Some(value.payload_bytes()))), // Throws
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
                Kind::Bool | Kind::BoolNull => {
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
                Kind::ObjectId | Kind::ObjectIdNull if is_null => object_id::null_set_null(self.p, ndx), // Throws
                Kind::ObjectId | Kind::ObjectIdNull => {
                    let bytes = value.payload_bytes();
                    object_id::set(self.p, ndx, bytes.first_chunk::<12>().expect("there are 16 bytes")) // Throws
                }
                Kind::Uuid | Kind::UuidNull if is_null => uuid::null_set_null(self.p, ndx), // Throws
                Kind::Uuid | Kind::UuidNull => uuid::set(self.p, ndx, &value.payload_bytes()), // Throws
                Kind::Int | Kind::Mixed | Kind::Key | Kind::TypedLink | Kind::Backlink | Kind::Ref => unreachable!(),
            }
        }
    }

    /// `arr.get_any(ndx)`. A string or a binary value points to its data in the leaf.
    pub(crate) fn get_any(self, ndx: usize) -> Mixed {
        assert!(ndx < self.len());
        let bool_value = |value: i64| Mixed::from_bool(value != 0);
        let mut value = Mixed::NULL;
        // SAFETY: the accessor is attached, of this class and has the element.
        unsafe {
            match self.kind {
                Kind::Int | Kind::Backlink => return Mixed::from_int(self.base().get(ndx)),
                Kind::IntNull => return self.nullable_ints().get(ndx).map_or(Mixed::NULL, Mixed::from_int),
                Kind::Bool => return bool_value(self.base().get(ndx)),
                Kind::BoolNull => match self.base().get(ndx) {
                    BOOL_NULL => {}
                    element => return bool_value(element),
                },
                Kind::Float => {
                    let number = self.floats().get_nullable(ndx);
                    return number.map_or(Mixed::NULL, |v| Mixed::new(data_type::FLOAT, [v.to_bits().into(), 0]));
                }
                Kind::Double => return self.doubles().get_nullable(ndx).map_or(Mixed::NULL, Mixed::from_double),
                Kind::Timestamp => {
                    let (seconds, nanoseconds) = self.timestamps();
                    if let Some(seconds) = seconds.get(ndx) {
                        let nanoseconds = nanoseconds.get(ndx) as u32;
                        return Mixed::new(data_type::TIMESTAMP, [seconds as u64, nanoseconds.into()]);
                    }
                }
                Kind::Key => match self.base().get(ndx) {
                    0 => {}
                    key => return Mixed::new(data_type::LINK, [(key - 1) as u64, 0]),
                },
                Kind::String => _ = array_string::get_any(&mut value, self.p, ndx),
                Kind::Binary => _ = array_binary::get_any(&mut value, self.p, ndx),
                Kind::Mixed => _ = array_mixed::get(&mut value, self.p, ndx),
                Kind::Decimal => _ = array_decimal128::get_any(&mut value, self.p, ndx),
                Kind::ObjectId => _ = object_id::get_any(&mut value, self.p, ndx),
                Kind::ObjectIdNull => _ = object_id::null_get_any(&mut value, self.p, ndx),
                Kind::Uuid => _ = uuid::get_any(&mut value, self.p, ndx),
                Kind::UuidNull => _ = uuid::null_get_any(&mut value, self.p, ndx),
                Kind::TypedLink | Kind::Ref => unreachable!("no caller asks for these"),
            }
        }
        value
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
                Kind::Bool | Kind::BoolNull => self.base().insert(ndx, if nullable { BOOL_NULL } else { 0 }), // Throws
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
                Kind::ObjectId | Kind::ObjectIdNull => {
                    object_id::null_insert(self.p, ndx, &Opt::from((!nullable).then_some([0; 12]))) // Throws
                }
                Kind::Uuid | Kind::UuidNull => {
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
                Kind::Int | Kind::Bool | Kind::BoolNull | Kind::Key | Kind::Ref => self.base().erase(ndx), // Throws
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
                Kind::ObjectId | Kind::ObjectIdNull => object_id::erase(self.p, ndx), // Throws
                Kind::Uuid | Kind::UuidNull => uuid::erase(self.p, ndx), // Throws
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
                Kind::Int | Kind::Bool | Kind::BoolNull | Kind::Key | Kind::Backlink | Kind::Ref => {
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
                Kind::ObjectId | Kind::ObjectIdNull => object_id::move_(self.p, dst.p, ndx), // Throws
                Kind::Uuid | Kind::UuidNull => uuid::move_(self.p, dst.p, ndx), // Throws
            }
        }
    }
}
