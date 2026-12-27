//! `Geospatial`'s copy constructor (`m_value(other.m_value)`, `m_region`
//! left null) and the two out-of-line pieces it uses: the
//! `mpark::variant` copy constructor and `vector<vector<GeoPoint>>`'s copy
//! constructor. Their only linked definer was driver.o.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::libstdcxx::StdVec;
use crate::query_engine::{rd, wr};
use core::mem::size_of;
use core::ptr::null_mut;

const _: () = assert!(L::Geospatial_SIZE == 64 && L::Geospatial_m_index == 48 && L::Geospatial_m_region == 56);
const _: () = assert!(L::GeoPoint_SIZE == 24 && L::GeoBox_SIZE == 48 && L::GeoCircle_SIZE == 32);

/// `GeoPoint`: longitude, latitude and altitude, trivially copyable.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GeoPoint(pub(crate) [f64; 3]);
const _: () = assert!(size_of::<GeoPoint>() == L::GeoPoint_SIZE);

/// `std::vector<GeoPoint>`, one ring of a polygon.
pub(crate) type Ring = StdVec<GeoPoint>;
/// `std::vector<std::vector<GeoPoint>>`
pub(crate) type Rings = StdVec<Ring>;
// SAFETY: a ring's three pointers point into its own heap buffer, never into
// the `StdVec` itself, so a ring can move as Rust moves it.
unsafe impl crate::libstdcxx::Movable for Ring {}
const _: () = assert!(size_of::<Ring>() == 24 && size_of::<Rings>() == 24);

const VALUELESS: u32 = u32::MAX;
const IX_POINT: u32 = 1;
const IX_BOX: u32 = 2;
const IX_POLYGON: u32 = 3;
const IX_CIRCLE: u32 = 4;

/// Frees a vector's buffer (its elements need no destructor).
///
/// # Safety
///
/// `v` owns its buffer, which is not used again.
unsafe fn vec_free<T>(v: &StdVec<T>) {
    if !v.begin().is_null() {
        // SAFETY: the caller guarantees `v` owns its `capacity_bytes` block.
        unsafe { operator_delete(v.begin().cast(), v.capacity_bytes()) };
    }
}

/// Destroys the inner vectors built so far and the outer storage (the
/// unwinding path of the copy constructor).
struct PolyGuard {
    outer: *mut Rings,
    storage: *mut Ring,
    built: usize,
}
impl Drop for PolyGuard {
    fn drop(&mut self) {
        // SAFETY: the first `built` rings of `storage` are complete copies
        // that own their buffers, and `outer` owns `storage`.
        unsafe {
            for i in 0..self.built {
                vec_free(&*self.storage.add(i));
            }
            vec_free(&*self.outer);
        }
    }
}

/// `std::vector<std::vector<GeoPoint>>::vector(const vector&)`: the outer
/// storage first, then each inner vector in order (an empty one allocates
/// nothing).
///
/// # Safety
///
/// `this` is writable vector storage and `other` a constructed vector.
#[export_name = "_ZNSt6vectorIS_IN5realm8GeoPointESaIS1_EESaIS3_EEC2ERKS5_"]
pub unsafe extern "C-unwind" fn poly_vec_copy_c2(this: *mut u8, other: *const u8) {
    let this = this.cast::<Rings>();
    // SAFETY: the caller guarantees `other` is constructed.
    let src = unsafe { &*other.cast::<Rings>() }.as_slice();
    let n = src.len();
    let bytes = core::mem::size_of_val(src);
    // SAFETY: the caller guarantees `this` is writable; a fresh block of `n`
    // rings is owned by the vector, which holds no element yet.
    let storage = unsafe {
        this.write(StdVec::EMPTY);
        let storage = if bytes == 0 { null_mut() } else { operator_new(bytes).cast::<Ring>() };
        this.write(StdVec::from_raw_parts(storage, storage, storage.wrapping_add(n)));
        storage
    };
    // While the inner vectors are built the outer `end` still equals begin;
    // the guard frees what exists if an allocation throws.
    let mut guard = PolyGuard { outer: this, storage, built: 0 };
    for (i, ring) in src.iter().enumerate() {
        let pts = ring.as_slice();
        let ib = core::mem::size_of_val(pts);
        // SAFETY: ring `i` of the fresh storage is free; its copy owns a fresh
        // block of exactly `pts.len()` points, filled before it is published.
        unsafe {
            let dst = storage.add(i);
            dst.write(StdVec::EMPTY);
            let p = if ib == 0 { null_mut() } else { operator_new(ib).cast::<GeoPoint>() };
            if ib != 0 {
                core::ptr::copy_nonoverlapping(pts.as_ptr(), p, pts.len());
            }
            let end = p.wrapping_add(pts.len());
            dst.write(StdVec::from_raw_parts(p, end, end));
        }
        guard.built = i + 1;
    }
    core::mem::forget(guard);
    // SAFETY: all `n` rings are constructed and owned by the vector.
    unsafe { this.write(StdVec::from_raw_parts(storage, storage.wrapping_add(n), storage.wrapping_add(n))) };
}
/// # Safety
///
/// As [`poly_vec_copy_c2`].
#[export_name = "_ZNSt6vectorIS_IN5realm8GeoPointESaIS1_EESaIS3_EEC1ERKS5_"]
pub unsafe extern "C-unwind" fn poly_vec_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the same contract.
    unsafe { poly_vec_copy_c2(this, other) }
}

/// `mpark::detail::copy_constructor<traits<monostate, GeoPoint, GeoBox,
/// GeoPolygon, GeoCircle>>::copy_constructor(const copy_constructor&)`:
/// valueless first, then the alternative copied and the index set.
///
/// # Safety
///
/// `this` is writable variant storage and `other` a constructed variant.
#[export_name = "_ZN5mpark6detail16copy_constructorINS0_6traitsIJNS_9monostateEN5realm8GeoPointENS4_6GeoBoxENS4_10GeoPolygonENS4_9GeoCircleEEEELNS0_5TraitE1EEC2ERKSB_"]
pub unsafe extern "C-unwind" fn geo_variant_copy_c2(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees both; the index is at `m_index`, and
    // each alternative is copied by its own size or copy constructor.
    unsafe {
        wr::<u32>(this, L::Geospatial_m_index, VALUELESS);
        let ix: u32 = rd(other, L::Geospatial_m_index);
        wr::<u8>(this, 0, 0);
        if ix == VALUELESS {
            return;
        }
        match ix {
            IX_POINT => core::ptr::copy_nonoverlapping(other, this, L::GeoPoint_SIZE),
            IX_BOX => core::ptr::copy_nonoverlapping(other, this, L::GeoBox_SIZE),
            IX_POLYGON => poly_vec_copy_c1(this, other),
            IX_CIRCLE => core::ptr::copy_nonoverlapping(other, this, L::GeoCircle_SIZE),
            _ => {}
        }
        wr::<u32>(this, L::Geospatial_m_index, rd(other, L::Geospatial_m_index));
    }
}
/// # Safety
///
/// As [`geo_variant_copy_c2`].
#[export_name = "_ZN5mpark6detail16copy_constructorINS0_6traitsIJNS_9monostateEN5realm8GeoPointENS4_6GeoBoxENS4_10GeoPolygonENS4_9GeoCircleEEEELNS0_5TraitE1EEC1ERKSB_"]
pub unsafe extern "C-unwind" fn geo_variant_copy_c1(this: *mut u8, other: *const u8) {
    // SAFETY: the same contract.
    unsafe { geo_variant_copy_c2(this, other) }
}

/// `Geospatial::Geospatial(const Geospatial&)`.
///
/// # Safety
///
/// `this` is writable `Geospatial` storage and `other` a constructed one.
pub(crate) unsafe fn geospatial_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees both; the region pointer is at `m_region`.
    unsafe {
        geo_variant_copy_c2(this, other);
        wr::<*mut u8>(this, L::Geospatial_m_region, null_mut());
    }
}
