//! The leaf accessors in a tree of values and in the expressions of a query, which have the size of the C++ class but no vtables:
//! [`Leaf`] selects the functions by the [`Kind`]. They are never moved. Everything else uses [`crate::leaf`].

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::marker::PhantomData;
use core::mem::offset_of;
use core::ptr;

use crate::abi::array::{construct_array_at, create_static, translate, Array, ArrayCell, ArrayPtr, MemRef};
use crate::abi::layout as L;
use crate::array_fixed_bytes::{object_id, uuid};
use crate::array_integer::NullableInts;
use crate::basic_array::BasicArray;
use crate::cluster_tree::ClusterTree;
pub(crate) use crate::leaf::Kind;
use crate::{array_backlink, array_binary, array_decimal128, array_integer, array_mixed, array_string, array_timestamp};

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
    accessor: PhantomData<&'a ()>,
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
