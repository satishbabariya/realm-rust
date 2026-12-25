//! `Geospatial`'s copy constructor (`m_value(other.m_value)`, `m_region`
//! left null) and the two out-of-line pieces it uses: the
//! `mpark::variant` copy constructor and `vector<vector<GeoPoint>>`'s copy
//! constructor. Their only linked definer was driver.o.

use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new};
use crate::query_engine::{rd, wr};

const _: () = assert!(L::Geospatial_SIZE == 64 && L::Geospatial_m_index == 48 && L::Geospatial_m_region == 56);
const _: () = assert!(L::GeoPoint_SIZE == 24 && L::GeoBox_SIZE == 48 && L::GeoCircle_SIZE == 32);

const VALUELESS: u32 = u32::MAX;
const IX_POINT: u32 = 1;
const IX_BOX: u32 = 2;
const IX_POLYGON: u32 = 3;
const IX_CIRCLE: u32 = 4;

/// Frees `[begin, cap)` of a vector seen at `v` (three pointers).
unsafe fn vec_free(v: *const u8) {
    let b: *mut u8 = rd(v, 0);
    if !b.is_null() {
        operator_delete(b, rd::<usize>(v, 16) - b as usize);
    }
}

/// Destroys the inner vectors built so far and the outer storage (the
/// unwinding path of the copy constructor).
struct PolyGuard {
    outer: *mut u8,
    storage: *mut u8,
    built: usize,
    armed: bool,
}
impl Drop for PolyGuard {
    fn drop(&mut self) {
        if self.armed {
            unsafe {
                for i in 0..self.built {
                    vec_free(self.storage.add(i * 24));
                }
                vec_free(self.outer.cast_const());
            }
        }
    }
}

/// `std::vector<std::vector<GeoPoint>>::vector(const vector&)`: the outer
/// storage first, then each inner vector in order (an empty one allocates
/// nothing).
#[export_name = "_ZNSt6vectorIS_IN5realm8GeoPointESaIS1_EESaIS3_EEC2ERKS5_"]
pub unsafe extern "C-unwind" fn poly_vec_copy_c2(this: *mut u8, other: *const u8) {
    let ob: *const u8 = rd(other, 0);
    let oe: *const u8 = rd(other, 8);
    let bytes = oe as usize - ob as usize;
    wr::<[usize; 3]>(this, 0, [0; 3]);
    let storage = if bytes == 0 { core::ptr::null_mut() } else { operator_new(bytes) };
    wr(this, 0, storage);
    wr(this, 8, storage);
    wr(this, 16, storage.wrapping_add(bytes));
    let mut guard = PolyGuard { outer: this, storage, built: 0, armed: false };
    // While the inner vectors are built the outer `end` still equals begin;
    // the guard frees what exists if an allocation throws.
    let n = bytes / 24;
    guard.armed = true;
    for i in 0..n {
        let src = ob.add(i * 24);
        let dst = storage.add(i * 24);
        let sb: *const u8 = rd(src, 0);
        let se: *const u8 = rd(src, 8);
        let ib = se as usize - sb as usize;
        wr::<[usize; 3]>(dst, 0, [0; 3]);
        let p = if ib == 0 { core::ptr::null_mut() } else { operator_new(ib) };
        if ib != 0 {
            core::ptr::copy_nonoverlapping(sb, p, ib);
        }
        wr(dst, 0, p);
        wr(dst, 8, p.wrapping_add(ib));
        wr(dst, 16, p.wrapping_add(ib));
        guard.built = i + 1;
    }
    guard.armed = false;
    wr(this, 8, storage.wrapping_add(bytes));
}
#[export_name = "_ZNSt6vectorIS_IN5realm8GeoPointESaIS1_EESaIS3_EEC1ERKS5_"]
pub unsafe extern "C-unwind" fn poly_vec_copy_c1(this: *mut u8, other: *const u8) {
    poly_vec_copy_c2(this, other)
}

/// `mpark::detail::copy_constructor<traits<monostate, GeoPoint, GeoBox,
/// GeoPolygon, GeoCircle>>::copy_constructor(const copy_constructor&)`:
/// valueless first, then the alternative copied and the index set.
#[export_name = "_ZN5mpark6detail16copy_constructorINS0_6traitsIJNS_9monostateEN5realm8GeoPointENS4_6GeoBoxENS4_10GeoPolygonENS4_9GeoCircleEEEELNS0_5TraitE1EEC2ERKSB_"]
pub unsafe extern "C-unwind" fn geo_variant_copy_c2(this: *mut u8, other: *const u8) {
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
#[export_name = "_ZN5mpark6detail16copy_constructorINS0_6traitsIJNS_9monostateEN5realm8GeoPointENS4_6GeoBoxENS4_10GeoPolygonENS4_9GeoCircleEEEELNS0_5TraitE1EEC1ERKSB_"]
pub unsafe extern "C-unwind" fn geo_variant_copy_c1(this: *mut u8, other: *const u8) {
    geo_variant_copy_c2(this, other)
}

/// `Geospatial::Geospatial(const Geospatial&)`.
pub(crate) unsafe fn geospatial_copy(this: *mut u8, other: *const u8) {
    geo_variant_copy_c2(this, other);
    wr::<*mut u8>(this, L::Geospatial_m_region, core::ptr::null_mut());
}
