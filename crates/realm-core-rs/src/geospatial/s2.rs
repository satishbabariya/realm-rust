//! The C++ S2 library: the classes and functions that `geospatial.cpp` uses.
//!
//! The layout facts were read from the object code of the oracle, because the layout probe
//! cannot include the S2 headers.

use core::mem::{offset_of, MaybeUninit};
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use crate::libstdcxx::{CxxBox, StdString, StdVec};

/// `S2Point`, which is a `Vector3<double>`.
pub(super) type S2Point = [f64; 3];

/// `S2LatLng`, in radians.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct LatLng {
    lat: f64,
    lng: f64,
}

/// `S2Loop`
#[repr(C)]
pub(super) struct S2Loop {
    _start: [u64; 9],
    _padding: i32,
    depth: i32,
    _end: [u64; 17],
}

/// `S2Polygon`
#[repr(C)]
pub(super) struct S2Polygon {
    _vptr: *const u8,
    loops: StdVec<*mut S2Loop>,
    _end: [u64; 6],
}

/// `S2Cap`
#[repr(C)]
#[derive(Clone, Copy)]
struct S2Cap {
    _vptr: *const u8,
    _data: [f64; 4],
}

const _: () = {
    assert!(size_of::<S2Loop>() == 0xd8 && offset_of!(S2Loop, depth) == 0x4c);
    assert!(size_of::<S2Polygon>() == 0x50 && offset_of!(S2Polygon, loops) == 8);
    assert!(size_of::<S2Cap>() == 0x28);
};

// The classes are returned by a hidden pointer.
extern "C-unwind" {
    #[link_name = "_ZN9S2PolygonC1Ev"]
    fn s2polygon_c1(this: *mut S2Polygon);
    #[link_name = "_ZN9S2Polygon7IsValidERKSt6vectorIP6S2LoopSaIS2_EEPNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn s2polygon_is_valid_loops(loops: &StdVec<*mut S2Loop>, err: &mut StdString) -> bool;
    #[link_name = "_ZN9S2Polygon4InitEPSt6vectorIP6S2LoopSaIS2_EE"]
    fn s2polygon_init(this: &mut S2Polygon, loops: &mut StdVec<*mut S2Loop>);
    #[link_name = "_ZNK9S2Polygon12IsNormalizedEPNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn s2polygon_is_normalized(this: &S2Polygon, err: &mut StdString) -> bool;
    #[link_name = "_ZNK9S2Polygon17GetLastDescendantEi"]
    fn s2polygon_get_last_descendant(this: &S2Polygon, ndx: i32) -> i32;

    #[link_name = "_ZN6S2LoopC1ERKSt6vectorI7Vector3IdESaIS2_EE"]
    fn s2loop_c1(this: *mut S2Loop, vertices: &StdVec<S2Point>);
    #[link_name = "_ZNK6S2Loop7IsValidEPNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn s2loop_is_valid(this: &S2Loop, err: &mut StdString) -> bool;
    #[link_name = "_ZN6S2Loop9NormalizeEv"]
    fn s2loop_normalize(this: &mut S2Loop);
    #[link_name = "_ZNK6S2Loop8ContainsEPKS_"]
    fn s2loop_contains(this: &S2Loop, other: &S2Loop) -> bool;

    #[link_name = "_ZNK8S2LatLng10NormalizedEv"]
    fn s2latlng_normalized(ret: *mut LatLng, this: &LatLng) -> *mut LatLng;
    #[link_name = "_ZNK8S2LatLng7ToPointEv"]
    fn s2latlng_to_point(ret: *mut S2Point, this: &LatLng) -> *mut S2Point;
    #[link_name = "_ZN5S2Cap13FromAxisAngleERK7Vector3IdERK7S1Angle"]
    fn s2cap_from_axis_angle(ret: *mut S2Cap, axis: &S2Point, angle: &f64) -> *mut S2Cap;
}

/// The result of a function that writes it.
///
/// # Safety
/// `call` must write a `T` at its argument.
unsafe fn returned<T>(call: impl FnOnce(*mut T) -> *mut T) -> T {
    let mut result = MaybeUninit::uninit();
    call(result.as_mut_ptr());
    // SAFETY: same contract.
    unsafe { result.assume_init() }
}

impl LatLng {
    pub(super) fn from_degrees(lat: f64, lng: f64) -> Self {
        /// `M_PI / 180`
        const RADIANS: f64 = f64::from_bits(0x3f91df46a2529d39);
        LatLng { lat: RADIANS * lat, lng: RADIANS * lng }
    }

    /// `is_valid()`
    pub(super) fn is_valid(&self) -> bool {
        self.lat.abs() <= core::f64::consts::FRAC_PI_2 && self.lng.abs() <= core::f64::consts::PI
    }

    /// `Normalized()`
    pub(super) fn normalized(&self) -> Self {
        // SAFETY: the function writes the result, which is two numbers.
        unsafe { returned(|ret| s2latlng_normalized(ret, self)) }
    }

    /// `ToPoint()`
    pub(super) fn to_point(self) -> S2Point {
        // SAFETY: the function writes the result, which is three numbers.
        unsafe { returned(|ret| s2latlng_to_point(ret, &self)) }
    }
}

impl S2Loop {
    /// `new S2Loop(vertices)`. Only a [`Region`] deletes it.
    pub(super) fn new(vertices: &StdVec<S2Point>) -> CxxBox<Self> {
        // SAFETY: this is the constructor.
        unsafe { CxxBox::construct(|this| s2loop_c1(this, vertices)) } // Throws
    }

    /// `IsValid(err)`: writes the reason to `err` if it is not.
    pub(super) fn is_valid(&self, err: &mut StdString) -> bool {
        // SAFETY: both objects are valid.
        unsafe { s2loop_is_valid(self, err) }
    }

    /// `Normalize()`
    pub(super) fn normalize(&mut self) {
        // SAFETY: the loop is valid.
        unsafe { s2loop_normalize(self) }
    }

    /// `Contains(other)`
    pub(super) fn contains(&self, other: &Self) -> bool {
        // SAFETY: both loops are valid.
        unsafe { s2loop_contains(self, other) }
    }

    pub(super) fn depth(&self) -> i32 {
        self.depth
    }
}

impl S2Polygon {
    /// `static IsValid(loops, err)`
    ///
    /// # Safety
    /// The pointers must be those of valid loops.
    pub(super) unsafe fn are_loops_valid(loops: &StdVec<*mut S2Loop>, err: &mut StdString) -> bool {
        // SAFETY: same contract.
        unsafe { s2polygon_is_valid_loops(loops, err) }
    }

    /// `Init(loops)`: takes the loops, and clears the vector.
    ///
    /// # Safety
    /// The pointers must be those of valid loops from `new`, which nothing else owns.
    pub(super) unsafe fn init(&mut self, loops: &mut StdVec<*mut S2Loop>) {
        // SAFETY: same contract.
        unsafe { s2polygon_init(self, loops) }
    }

    /// `IsNormalized(err)`
    pub(super) fn is_normalized(&self, err: &mut StdString) -> bool {
        // SAFETY: both objects are valid.
        unsafe { s2polygon_is_normalized(self, err) }
    }

    /// `GetLastDescendant(0)`. There must be a loop.
    pub(super) fn last_descendant_of_first(&self) -> i32 {
        assert!(!self.loops.is_empty());
        // SAFETY: the polygon is valid and has this loop.
        unsafe { s2polygon_get_last_descendant(self, 0) }
    }

    pub(super) fn loops(&self) -> impl ExactSizeIterator<Item = &S2Loop> {
        // SAFETY: the polygon owns its loops.
        self.loops.as_slice().iter().map(|&s2_loop| unsafe { &*s2_loop })
    }
}

/// `std::unique_ptr<S2Region>`: an object of one of the classes here, which it deletes.
#[repr(transparent)]
pub(super) struct Region(NonNull<u8>);

/// The function in vtable slot `slot` (a byte offset from the address point) of
/// the C++ object at `obj`.
///
/// # Safety
/// `obj` must point to a live C++ object with a vptr at offset 0 and a function
/// in that slot. `F` must be the function pointer type of that function.
#[inline]
unsafe fn vtable_fn<F: Copy>(obj: *const u8, slot: usize) -> F {
    const { assert!(size_of::<F>() == size_of::<*const u8>()) };
    // SAFETY: the caller guarantees the vptr and the slot, and that the slot
    // holds an `F`, which is pointer-sized as checked above.
    unsafe {
        let vptr = *obj.cast::<*const u8>();
        *vptr.add(slot).cast::<F>()
    }
}

impl Region {
    /// # Safety
    /// `region` must be from the `new` of a subclass of `S2Region`, and nothing else owns it.
    pub(super) unsafe fn from_raw<T>(region: *mut T) -> Self {
        Region(NonNull::new(region.cast()).expect("the region is not null"))
    }

    /// `make_unique<S2Cap>(S2Cap::FromAxisAngle(axis, angle))`
    pub(super) fn cap(axis: &S2Point, angle: f64) -> Self {
        // SAFETY: the function writes the cap, which has no pointers to itself.
        unsafe {
            let cap = returned(|ret| s2cap_from_axis_angle(ret, axis, &angle));
            Self::from_raw(CxxBox::new(cap).into_raw()) // Throws
        }
    }

    /// `VirtualContainsPoint(point)`
    pub(super) fn contains(&self, point: &S2Point) -> bool {
        const VIRTUAL_CONTAINS_POINT: usize = 0x38;
        type ContainsPoint = unsafe extern "C-unwind" fn(*const u8, &S2Point) -> bool;
        let this = self.0.as_ptr();
        // SAFETY: the object is valid. The slot has this signature.
        unsafe { vtable_fn::<ContainsPoint>(this, VIRTUAL_CONTAINS_POINT)(this, point) }
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        const DELETING_DESTRUCTOR: usize = 0x08;
        type Delete = unsafe extern "C-unwind" fn(*mut u8);
        let this = self.0.as_ptr();
        // SAFETY: this owns the object, which is not used again. The slot has this signature.
        unsafe { vtable_fn::<Delete>(this, DELETING_DESTRUCTOR)(this) }
    }
}

/// `std::unique_ptr<S2Polygon>`
pub(super) struct PolygonBox(Region);

impl PolygonBox {
    /// `make_unique<S2Polygon>()`
    pub(super) fn new() -> Self {
        // SAFETY: this is the constructor.
        unsafe { PolygonBox(Region::from_raw(CxxBox::construct(|this| s2polygon_c1(this)).into_raw())) } // Throws
    }

    pub(super) fn into_region(self) -> Region {
        self.0
    }
}

impl Deref for PolygonBox {
    type Target = S2Polygon;
    fn deref(&self) -> &S2Polygon {
        // SAFETY: the object is a valid polygon.
        unsafe { self.0 .0.cast().as_ref() }
    }
}

impl DerefMut for PolygonBox {
    fn deref_mut(&mut self) -> &mut S2Polygon {
        // SAFETY: as in `deref`. `&mut self` makes the access unique.
        unsafe { self.0 .0.cast().as_mut() }
    }
}
