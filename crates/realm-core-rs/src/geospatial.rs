//! `realm/geospatial.cpp`: `Geospatial`, `GeoRegion`, `GeoBox`, and the GeoJSON
//! polygon validation that turns a `GeoPolygon` into an `S2Polygon`.
//!
//! The S2 library stays C++: every S2 call here is out of line in the oracle
//! too (`S2Polygon`, `S2Loop`, `S2LatLng::Normalized`/`ToPoint`,
//! `S2Cap::FromAxisAngle`), so they are bound by their mangled names. The few
//! S2 layout facts the oracle reads inline are hardcoded below from its object
//! code, because the layout probe cannot include the S2 headers.
//!
//! `Lst<double>`, `Obj` and `Table` members are called out of line (list.o,
//! obj.o, table.o are unported); where the oracle inlines a `Lst<double>`
//! constructor, the out-of-line `Lst(const Obj&, ColKey)` builds the same
//! object without allocating.

use core::ffi::CStr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::abi::layout as L;
use crate::array_string_short::{find_first, StringData};
use crate::cxx::{noexcept, operator_new, CxxObj, PendingException, StdStringObj};
use crate::error_codes::code;
use crate::index_string::vec::{CVec, LocalVec};
use crate::serializer::{s_append, s_bytes, s_init_empty, s_len, s_ptr};
use crate::status::error_info_create;
use crate::table_ref::{const_table_ref_bool, table_ref_arrow, TableRefRepr};
use crate::to_string::{ostream_insert, printable_ctor_c1, Ostream};
use crate::unicode::{std_string_dispose, std_string_from_bytes};

/// `__FILE__` of geospatial.cpp as the oracle was compiled.
const GEOSPATIAL_CPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/geospatial.cpp\0");

/// `realm::GeoPoint`: longitude, latitude, altitude (NaN = none).
type GeoPoint = [f64; 3];
/// `S2Point` (`Vector3<double>`).
type S2Point = [f64; 3];
/// `S2LatLng`: (lat, lng) in radians.
type S2LatLng = [f64; 2];

const _: () = {
    assert!(core::mem::size_of::<GeoPoint>() == L::GeoPoint_SIZE);
    assert!(L::GeoPoint_longitude == 0 && L::GeoPoint_latitude == 8 && L::GeoPoint_altitude == 16);
    assert!(L::GeoBox_lo == 0 && L::GeoBox_hi == 24 && L::GeoBox_SIZE == 48);
    assert!(L::GeoCircle_radius_radians == 0 && L::GeoCircle_center == 8);
    assert!(L::GeoPolygon_points == 0 && L::GeoPolygon_SIZE == 24);
    assert!(L::GeoRegion_SIZE == 16);
    assert!(L::StatusErrorInfo_SIZE == 40 && L::StatusErrorInfo_m_refs == 0 && L::StatusErrorInfo_m_reason == 8);
};

/// `GeoRegion::m_region` (`unique_ptr<S2Region>`) and `m_status` (`Status`).
const GR_REGION: usize = 0;
const GR_STATUS: usize = 8;

/// `Geospatial::Type` / variant index.
const T_INVALID: u32 = 0;
const T_POINT: u32 = 1;
const T_BOX: u32 = 2;
const T_POLYGON: u32 = 3;
const T_CIRCLE: u32 = 4;
const VALUELESS: u32 = u32::MAX;

/// S2 object sizes and the members the oracle reads inline.
const S2POLYGON_SIZE: usize = 0x50;
const S2POLYGON_LOOPS: usize = 8; // std::vector<S2Loop*> loops_
const S2LOOP_SIZE: usize = 0xd8;
const S2LOOP_DEPTH: usize = 0x4c; // int depth_
const S2CAP_SIZE: usize = 0x28;
/// `S2Region::VirtualContainsPoint(const S2Point&)` vtable byte offset.
const S2REGION_VIRTUAL_CONTAINS_POINT: usize = 0x38;
/// The deleting destructor's vtable byte offset.
const VSLOT_D0: usize = 8;

/// `M_PI / 180` (`S1Angle::Degrees`).
const DEG_TO_RAD: f64 = f64::from_bits(0x3f91df46a2529d39);

#[allow(clashing_extern_declarations, improper_ctypes)]
extern "C-unwind" {
    #[link_name = "_ZdlPvm"]
    fn operator_delete(p: *mut u8, n: usize);
    #[link_name = "_ZN5realm4util9terminateEPKcS2_lOSt16initializer_listINS0_9PrintableEE"]
    fn util_terminate(msg: *const u8, file: *const u8, line: i64, values: *mut [usize; 2]) -> !;
    #[link_name = "_ZN5mpark24throw_bad_variant_accessEv"]
    fn throw_bad_variant_access() -> !;

    // --- S2 ---
    #[link_name = "_ZN9S2PolygonC1Ev"]
    fn s2polygon_c1(this: *mut u8);
    #[link_name = "_ZN6S2LoopC1ERKSt6vectorI7Vector3IdESaIS2_EE"]
    fn s2loop_c1(this: *mut u8, vertices: *const CVec<S2Point>);
    #[link_name = "_ZNK6S2Loop7IsValidEPNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn s2loop_is_valid(this: *const u8, err: *mut u8) -> bool;
    #[link_name = "_ZN6S2Loop9NormalizeEv"]
    fn s2loop_normalize(this: *mut u8);
    #[link_name = "_ZNK6S2Loop8ContainsEPKS_"]
    fn s2loop_contains(this: *const u8, other: *const u8) -> bool;
    #[link_name = "_ZN9S2Polygon7IsValidERKSt6vectorIP6S2LoopSaIS2_EEPNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn s2polygon_is_valid_loops(loops: *const CVec<*mut u8>, err: *mut u8) -> bool;
    #[link_name = "_ZN9S2Polygon4InitEPSt6vectorIP6S2LoopSaIS2_EE"]
    fn s2polygon_init(this: *mut u8, loops: *mut CVec<*mut u8>);
    #[link_name = "_ZNK9S2Polygon12IsNormalizedEPNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE"]
    fn s2polygon_is_normalized(this: *const u8, err: *mut u8) -> bool;
    #[link_name = "_ZNK9S2Polygon17GetLastDescendantEi"]
    fn s2polygon_get_last_descendant(this: *const u8, i: i32) -> i32;
    #[link_name = "_ZNK8S2LatLng10NormalizedEv"]
    fn s2latlng_normalized(ret: *mut S2LatLng, this: *const S2LatLng);
    #[link_name = "_ZNK8S2LatLng7ToPointEv"]
    fn s2latlng_to_point(ret: *mut S2Point, this: *const S2LatLng);
    #[link_name = "_ZN5S2Cap13FromAxisAngleERK7Vector3IdERK7S1Angle"]
    fn s2cap_from_axis_angle(ret: *mut u8, axis: *const S2Point, angle: *const f64);
    #[link_name = "_ZN8S2RegionD2Ev"]
    fn s2region_d2(this: *mut u8);

    // --- Lst<double> (list.o) ---
    #[link_name = "_ZN5realm3LstIdEC1ERKNS_3ObjENS_6ColKeyE"]
    fn lst_c1(this: *mut u8, obj: *const u8, col: i64);
    #[link_name = "_ZN5realm3LstIdED1Ev"]
    fn lst_d1(this: *mut u8);
    #[link_name = "_ZNK5realm3LstIdE4sizeEv"]
    fn lst_size(this: *const u8) -> usize;
    #[link_name = "_ZNK5realm3LstIdE3getEm"]
    fn lst_get(this: *const u8, ndx: usize) -> f64;
    #[link_name = "_ZN5realm3LstIdE3setEmd"]
    fn lst_set(this: *mut u8, ndx: usize, v: f64) -> f64;
    #[link_name = "_ZN5realm3LstIdE6insertEmd"]
    fn lst_insert(this: *mut u8, ndx: usize, v: f64);
    #[link_name = "_ZN5realm3LstIdE6removeEmm"]
    fn lst_remove(this: *mut u8, from: usize, to: usize);

    // --- Obj / Table ---
    #[link_name = "_ZNK5realm3Obj3getINS_10StringDataEEET_NS_6ColKeyE"]
    fn obj_get_string(this: *const u8, col: i64) -> StringData;
    #[link_name = "_ZN5realm3Obj3setINS_10StringDataEEERS0_NS_6ColKeyET_b"]
    fn obj_set_string(this: *mut u8, col: i64, v: StringData, is_default: bool) -> *mut u8;
    #[link_name = "_ZN5realm3Obj6removeEv"]
    fn obj_remove(this: *mut u8);
    #[link_name = "_ZN5realm5Table15get_link_targetENS_6ColKeyE"]
    fn table_get_link_target(this: *mut u8, col: i64) -> TableRefRepr;
    #[link_name = "_ZNK5realm5Table14get_class_nameEv"]
    fn table_get_class_name(this: *const u8) -> StringData;
}

extern "C" {
    #[link_name = "_ZTV5S2Cap"]
    static S2CAP_VTABLE: [usize; 3];
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

#[inline]
unsafe fn fld<T>(p: *const u8, off: usize) -> *mut T {
    p.add(off) as *mut T
}

/// Runs `f` on scope exit unless disarmed (the C++ cleanup of a partially
/// built object while an exception unwinds).
struct Defer<F: FnMut()> {
    f: F,
    armed: bool,
}
impl<F: FnMut()> Defer<F> {
    fn new(f: F) -> Self {
        Defer { f, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}
impl<F: FnMut()> Drop for Defer<F> {
    fn drop(&mut self) {
        if self.armed {
            (self.f)()
        }
    }
}

/// A `std::vector<T>` seen as its three pointers (trivially copyable view).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RawVec<T> {
    begin: *mut T,
    end: *mut T,
    cap: *mut T,
}
impl<T> RawVec<T> {
    unsafe fn len(&self) -> usize {
        self.end.offset_from(self.begin) as usize
    }
    unsafe fn at(&self, i: usize) -> *mut T {
        self.begin.add(i)
    }
    /// `~vector()` storage release (sized delete of the capacity).
    unsafe fn free(&self) {
        if !self.begin.is_null() {
            operator_delete(self.begin.cast(), self.cap as usize - self.begin as usize);
        }
    }
}
/// `GeoPolygon::points` (`std::vector<std::vector<GeoPoint>>`).
type PolyVec = RawVec<RawVec<GeoPoint>>;
const _: () = assert!(core::mem::size_of::<PolyVec>() == L::GeoPolygon_SIZE);

/// `~vector<vector<GeoPoint>>()`
unsafe fn poly_vec_destroy(v: *const PolyVec) {
    let v = *v;
    let mut it = v.begin;
    while it != v.end {
        (*it).free();
        it = it.add(1);
    }
    v.free();
}

// --- util::Printable -------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy)]
struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}
const _: () = {
    assert!(core::mem::size_of::<Printable>() == L::Printable_SIZE);
    assert!(L::Printable_m_string_len == 8 && L::Printable_m_callback_data == 8 && L::Printable_m_callback_fn == 16);
};
fn p_uint(v: usize) -> Printable {
    Printable { kind: L::Printable_Type_Uint, _pad: 0, a: v as u64, b: 0 }
}
fn p_int(v: i64) -> Printable {
    Printable { kind: L::Printable_Type_Int, _pad: 0, a: v as u64, b: 0 }
}
fn p_double(v: f64) -> Printable {
    Printable { kind: L::Printable_Type_Double, _pad: 0, a: v.to_bits(), b: 0 }
}
fn p_bytes(s: &[u8]) -> Printable {
    Printable { kind: L::Printable_Type_String, _pad: 0, a: s.len() as u64, b: s.as_ptr() as u64 }
}
/// `Printable(const GeoPoint&)`: a callback printing `Geospatial(point)`.
fn p_geo_point(p: *const GeoPoint) -> Printable {
    let f: unsafe extern "C-unwind" fn(*mut Ostream, *const u8) = printable_geo_point_fn;
    Printable { kind: L::Printable_Type_Callback, _pad: 0, a: p as u64, b: f as usize as u64 }
}
/// `Printable(StringData)` (out of line in to_string.cpp).
unsafe fn p_string_data(s: StringData) -> Printable {
    let mut p = Printable { kind: 0, _pad: 0, a: 0, b: 0 };
    printable_ctor_c1((&raw mut p).cast(), s.data, s.size);
    p
}

/// `util::format(fmt, values...)` into the uninitialized string `ret`.
unsafe fn format_into(ret: *mut u8, fmt: &CStr, values: &[Printable]) {
    crate::to_string::format(ret, fmt.as_ptr().cast(), values.as_ptr().cast(), values.len());
}

/// A `std::string` local built by `f`, destroyed with the scope.
unsafe fn local_string(s: &mut StdStringObj, f: impl FnOnce(*mut u8)) -> *mut u8 {
    let p = s.ptr();
    f(p);
    s.constructed(std_string_dispose);
    p
}

#[inline]
fn sd(s: &[u8]) -> StringData {
    StringData { data: s.as_ptr(), size: s.len() }
}

// --- Status ----------------------------------------------------------------

/// `Status::ErrorInfo::unbind_ptr() const`
#[export_name = "_ZNK5realm6Status9ErrorInfo10unbind_ptrEv"]
pub unsafe extern "C" fn error_info_unbind_ptr(this: *mut u8) {
    if (*(this.add(L::StatusErrorInfo_m_refs) as *const AtomicU32)).fetch_sub(1, Ordering::AcqRel) == 1 {
        std_string_dispose(this.add(L::StatusErrorInfo_m_reason));
        operator_delete(this, L::StatusErrorInfo_SIZE);
    }
}

/// `*dst = std::move(*tmp)` for `Status` (then the moved-from temporary dies).
unsafe fn status_move_assign(dst: *mut *mut u8, tmp: *mut *mut u8) {
    let v = *tmp;
    *tmp = core::ptr::null_mut();
    let old = *dst;
    *dst = v;
    if !old.is_null() {
        error_info_unbind_ptr(old);
    }
}

/// `Status(ErrorCodes::InvalidQueryArg, "<literal>")` into `ret`.
unsafe fn status_literal(ret: *mut *mut u8, msg: &[u8]) {
    let mut s = StdStringObj::new();
    let p = local_string(&mut s, |p| std_string_from_bytes(p, msg));
    error_info_create(ret, code::InvalidQueryArg, p);
    s.destroy();
}

/// `Status(ErrorCodes::InvalidQueryArg, util::format(fmt, values...))` into `ret`.
unsafe fn status_format(ret: *mut *mut u8, fmt: &CStr, values: &[Printable]) {
    let mut s = StdStringObj::new();
    let p = local_string(&mut s, |p| format_into(p, fmt, values));
    error_info_create(ret, code::InvalidQueryArg, p);
    s.destroy();
}

// ---------------------------------------------------------------------------
// GeoPoint / GeoBox
// ---------------------------------------------------------------------------

#[inline]
fn eq_or_both_nan(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

/// `GeoPoint::operator==` (header inline)
#[inline]
fn geo_point_eq(a: &GeoPoint, b: &GeoPoint) -> bool {
    eq_or_both_nan(a[0], b[0]) && eq_or_both_nan(a[1], b[1]) && ((a[2].is_nan() && b[2].is_nan()) || a[2] == b[2])
}

/// `bool GeoPoint::operator==(const GeoPoint&) const`
#[export_name = "_ZNK5realm8GeoPointeqERKS0_"]
pub unsafe extern "C" fn geo_point_eq_export(this: *const GeoPoint, other: *const GeoPoint) -> bool {
    geo_point_eq(&*this, &*other)
}

/// `GeoPolygon GeoBox::to_polygon() const`
///
/// `GeoPolygon{{{lo, {lo.lng, hi.lat}, hi, {hi.lng, lo.lat}, lo}}}`: the inner
/// initializer list becomes a temporary vector, which the outer vector copies.
#[export_name = "_ZNK5realm6GeoBox10to_polygonEv"]
pub unsafe extern "C-unwind" fn geo_box_to_polygon(ret: *mut PolyVec, this: *const u8) -> *mut PolyVec {
    let lo = *fld::<GeoPoint>(this, L::GeoBox_lo);
    let hi = *fld::<GeoPoint>(this, L::GeoBox_hi);
    let pts: [GeoPoint; 5] = [lo, [lo[0], hi[1], f64::NAN], hi, [hi[0], lo[1], f64::NAN], lo];
    const BYTES: usize = 5 * L::GeoPoint_SIZE;

    let tmp = operator_new(BYTES) as *mut GeoPoint;
    core::ptr::copy_nonoverlapping(pts.as_ptr(), tmp, 5);
    let mut tmp_guard = Defer::new(move || operator_delete(tmp.cast(), BYTES));

    let outer = operator_new(core::mem::size_of::<RawVec<GeoPoint>>()) as *mut RawVec<GeoPoint>;
    let mut outer_guard = Defer::new(move || operator_delete(outer.cast(), core::mem::size_of::<RawVec<GeoPoint>>()));
    let inner = operator_new(BYTES) as *mut GeoPoint;
    outer_guard.disarm();
    core::ptr::copy_nonoverlapping(tmp, inner, 5);
    *outer = RawVec { begin: inner, end: inner.add(5), cap: inner.add(5) };
    *ret = RawVec { begin: outer, end: outer.add(1), cap: outer.add(1) };

    tmp_guard.disarm();
    operator_delete(tmp.cast(), BYTES);
    ret
}

/// `std::optional<GeoBox> GeoBox::from_polygon(const GeoPolygon&)`
/// (engaged flag at +0x30).
#[export_name = "_ZN5realm6GeoBox12from_polygonERKNS_10GeoPolygonE"]
pub unsafe extern "C" fn geo_box_from_polygon(ret: *mut u8, polygon: *const PolyVec) -> *mut u8 {
    let poly = *polygon;
    *ret.add(L::GeoBox_SIZE) = 0;
    if poly.len() != 1 {
        return ret;
    }
    let ring = *poly.at(0);
    if ring.len() != 5 {
        return ret;
    }
    let p = |i: usize| *ring.at(i);
    if !geo_point_eq(&p(0), &p(4)) {
        return ret;
    }
    let corner1: GeoPoint = [p(0)[0], p(2)[1], f64::NAN];
    let corner2: GeoPoint = [p(2)[0], p(0)[1], f64::NAN];
    if (geo_point_eq(&p(1), &corner1) && geo_point_eq(&p(3), &corner2))
        || (geo_point_eq(&p(1), &corner2) && geo_point_eq(&p(3), &corner1))
    {
        *fld::<GeoPoint>(ret, L::GeoBox_lo) = p(0);
        *fld::<GeoPoint>(ret, L::GeoBox_hi) = p(2);
        *ret.add(L::GeoBox_SIZE) = 1;
    }
    ret
}

// ---------------------------------------------------------------------------
// Geospatial basics
// ---------------------------------------------------------------------------

#[inline]
unsafe fn geo_index(this: *const u8) -> u32 {
    *fld::<u32>(this, L::Geospatial_m_index)
}

/// `Geospatial::Type Geospatial::get_type() const noexcept`
/// (`m_value.index()` narrowed to `uint8_t`).
#[export_name = "_ZNK5realm10Geospatial8get_typeEv"]
pub unsafe extern "C" fn geospatial_get_type(this: *const u8) -> u8 {
    geo_index(this) as u8
}

/// `~GeoRegion()` body: `m_status`, then `m_region` (virtual deleting dtor).
unsafe fn geo_region_destroy(this: *mut u8) {
    let st = *fld::<*mut u8>(this, GR_STATUS);
    if !st.is_null() {
        error_info_unbind_ptr(st);
    }
    let region = *fld::<*mut u8>(this, GR_REGION);
    if !region.is_null() {
        s2region_delete(region);
    }
}

/// `delete region` (virtual).
unsafe fn s2region_delete(region: *mut u8) {
    let vt = *(region as *const *const u8);
    let d0: unsafe extern "C-unwind" fn(*mut u8) = core::mem::transmute(*(vt.add(VSLOT_D0) as *const usize));
    d0(region)
}

#[export_name = "_ZN5realm9GeoRegionD1Ev"]
pub unsafe extern "C-unwind" fn geo_region_d1(this: *mut u8) {
    geo_region_destroy(this)
}
#[export_name = "_ZN5realm9GeoRegionD2Ev"]
pub unsafe extern "C-unwind" fn geo_region_d2(this: *mut u8) {
    geo_region_destroy(this)
}

/// `~Geospatial()`: `m_region`, then the variant (only `GeoPolygon` owns heap).
pub(crate) unsafe fn geospatial_destroy(this: *mut u8) {
    let region = *fld::<*mut u8>(this, L::Geospatial_m_region);
    if !region.is_null() {
        geo_region_destroy(region);
        operator_delete(region, L::GeoRegion_SIZE);
    }
    if geo_index(this) == T_POLYGON {
        poly_vec_destroy(this as *const PolyVec);
    }
}

#[export_name = "_ZN5realm10GeospatialD1Ev"]
pub unsafe extern "C-unwind" fn geospatial_d1(this: *mut u8) {
    geospatial_destroy(this)
}
#[export_name = "_ZN5realm10GeospatialD2Ev"]
pub unsafe extern "C-unwind" fn geospatial_d2(this: *mut u8) {
    geospatial_destroy(this)
}

#[export_name = "_ZNSt6vectorIS_IN5realm8GeoPointESaIS1_EESaIS3_EED1Ev"]
pub unsafe extern "C" fn poly_vec_d1(this: *mut PolyVec) {
    poly_vec_destroy(this)
}
#[export_name = "_ZNSt6vectorIS_IN5realm8GeoPointESaIS1_EESaIS3_EED2Ev"]
pub unsafe extern "C" fn poly_vec_d2(this: *mut PolyVec) {
    poly_vec_destroy(this)
}

/// `std::string Geospatial::get_type_string() const noexcept`
#[export_name = "_ZNK5realm10Geospatial15get_type_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn geospatial_get_type_string(ret: *mut u8, this: *const u8) -> *mut u8 {
    let s: &[u8] = match geospatial_get_type(this) as u32 {
        T_POINT => b"Point",
        T_BOX => b"Box",
        T_POLYGON => b"Polygon",
        T_CIRCLE => b"Circle",
        T_INVALID => b"Invalid",
        _ => {
            let mut empty: [usize; 2] = [0, 0];
            util_terminate(c"Unreachable code".as_ptr().cast(), GEOSPATIAL_CPP.as_ptr(), 108, &mut empty)
        }
    };
    std_string_from_bytes(ret, s);
    ret
}

// ---------------------------------------------------------------------------
// String conversion
// ---------------------------------------------------------------------------

/// `static std::string point_str(const GeoPoint&)`
unsafe fn point_str(ret: *mut u8, p: &GeoPoint) {
    if !p[2].is_nan() {
        format_into(ret, c"[%1, %2, %3]", &[p_double(p[0]), p_double(p[1]), p_double(p[2])]);
    } else {
        format_into(ret, c"[%1, %2]", &[p_double(p[0]), p_double(p[1])]);
    }
}

/// `static std::string polygon_str(const GeoPolygon&)`
unsafe fn polygon_str(ret: *mut u8, poly: *const PolyVec) {
    let poly = *poly;
    let mut points_obj = StdStringObj::new();
    let points = local_string(&mut points_obj, |p| s_init_empty(p));
    for i in 0..poly.len() {
        if i != 0 {
            s_append(points, b", ");
        }
        s_append(points, b"{");
        let ring = *poly.at(i);
        for j in 0..ring.len() {
            let mut tmp_obj = StdStringObj::new();
            let tmp = local_string(&mut tmp_obj, |p| point_str(p, &*ring.at(j)));
            let sep: &[u8] = if j == 0 { b"" } else { b", " };
            let mut s_obj = StdStringObj::new();
            let s = local_string(&mut s_obj, |p| format_into(p, c"%1%2", &[p_bytes(sep), p_bytes(s_bytes(tmp))]));
            s_append(points, s_bytes(s));
            s_obj.destroy();
            tmp_obj.destroy();
        }
        s_append(points, b"}");
    }
    format_into(ret, c"GeoPolygon(%1)", &[p_bytes(s_bytes(points))]);
    points_obj.destroy();
}

/// `std::string Geospatial::to_string() const`
#[export_name = "_ZNK5realm10Geospatial9to_stringB5cxx11Ev"]
pub unsafe extern "C-unwind" fn geospatial_to_string(ret: *mut u8, this: *const u8) -> *mut u8 {
    match geo_index(this) {
        VALUELESS => throw_bad_variant_access(),
        T_POINT => {
            let mut tmp_obj = StdStringObj::new();
            let tmp = local_string(&mut tmp_obj, |p| point_str(p, &*(this as *const GeoPoint)));
            format_into(ret, c"GeoPoint(%1)", &[p_bytes(s_bytes(tmp))]);
            tmp_obj.destroy();
        }
        T_BOX => {
            let mut local = RawVec::<RawVec<GeoPoint>> { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut() };
            geo_box_to_polygon(&mut local, this);
            let _g = Defer::new(|| poly_vec_destroy(&local));
            polygon_str(ret, &local);
        }
        T_POLYGON => polygon_str(ret, this as *const PolyVec),
        T_CIRCLE => {
            let mut tmp_obj = StdStringObj::new();
            let center = &*fld::<GeoPoint>(this, L::GeoCircle_center);
            let tmp = local_string(&mut tmp_obj, |p| point_str(p, center));
            let radius = *fld::<f64>(this, L::GeoCircle_radius_radians);
            format_into(ret, c"GeoCircle(%1, %2)", &[p_bytes(s_bytes(tmp)), p_double(radius)]);
            tmp_obj.destroy();
        }
        _ => std_string_from_bytes(ret, b"NULL"),
    }
    ret
}

/// `std::ostream& operator<<(std::ostream&, const Geospatial&)`
#[export_name = "_ZN5realmlsERSoRKNS_10GeospatialE"]
pub unsafe extern "C-unwind" fn geospatial_ostream_insert(os: *mut Ostream, geo: *const u8) -> *mut Ostream {
    let mut s_obj = StdStringObj::new();
    let s = local_string(&mut s_obj, |p| {
        geospatial_to_string(p, geo);
    });
    ostream_insert(os, s_ptr(s), s_len(s) as isize);
    s_obj.destroy();
    os
}

/// The `Printable(const GeoPoint&)` callback: `os << Geospatial(point)`.
#[export_name = "_ZZN5realm4util9PrintableC4INS_8GeoPointEvEERKT_ENUlRSoPKvE_4_FUNES7_S9_"]
pub unsafe extern "C-unwind" fn printable_geo_point_fn(os: *mut Ostream, p: *const u8) {
    let mut geo = CxxObj::<{ L::Geospatial_SIZE / 8 }>::new();
    let g = geo.ptr();
    core::ptr::copy_nonoverlapping(p, g, L::GeoPoint_SIZE);
    *fld::<u32>(g, L::Geospatial_m_index) = T_POINT;
    *fld::<*mut u8>(g, L::Geospatial_m_region) = core::ptr::null_mut();
    geo.constructed(|p| geospatial_destroy(p));
    geospatial_ostream_insert(os, g);
    geo.destroy();
}

// ---------------------------------------------------------------------------
// GeoRegion
// ---------------------------------------------------------------------------

/// `static Status coord_to_point(double lng, double lat, S2Point& out)`
unsafe fn coord_to_point(ret: *mut *mut u8, lng: f64, lat: f64, out: *mut S2Point) {
    *ret = core::ptr::null_mut();
    if !(lng.abs() <= 180.0 && lat.abs() <= 90.0) {
        status_format(ret, c"Longitude/latitude is out of bounds, lng: %1 lat: %2", &[p_double(lng), p_double(lat)]);
        return;
    }
    let ll: S2LatLng = [DEG_TO_RAD * lat, DEG_TO_RAD * lng];
    let mut norm: S2LatLng = [0.0; 2];
    s2latlng_normalized(&mut norm, &ll);
    let mut pt: S2Point = [0.0; 3];
    s2latlng_to_point(&mut pt, &norm);
    *out = pt;
}

/// `std::unique(v.begin(), v.end())` + erase, with `Vector3::operator==`.
unsafe fn erase_duplicate_adjacent_points(v: &mut CVec<S2Point>) {
    let n = v.len();
    if n == 0 {
        return;
    }
    let s = v.as_mut_slice();
    let mut first = 0;
    while first + 1 < n && s[first] != s[first + 1] {
        first += 1;
    }
    if first + 1 >= n {
        return;
    }
    let mut dest = first;
    for j in first + 2..n {
        if s[dest] != s[j] {
            dest += 1;
            s[dest] = s[j];
        }
    }
    v.truncate(dest + 1);
}

/// `static Status parse_polygon_coordinates(const GeoPolygon&, S2Polygon* out)`
unsafe fn parse_polygon_coordinates(ret: *mut *mut u8, polygon: *const PolyVec, out: *mut u8) {
    *ret = core::ptr::null_mut();
    let polygon = *polygon;
    let mut rings_local = LocalVec(CVec::<*mut u8>::new());
    let rings: *mut CVec<*mut u8> = &mut rings_local.0;
    (*rings).reserve(polygon.len());
    let mut err_obj = StdStringObj::new();
    let err = local_string(&mut err_obj, |p| s_init_empty(p));
    // The scope-exit guard: delete every ring S2 has not taken over.
    let _guard = Defer::new(|| {
        let r = &*rings;
        for k in 0..r.len() {
            s2region_delete(r.at(k));
        }
    });

    for i in 0..polygon.len() {
        let ring = *polygon.at(i);
        let mut points_local = LocalVec(CVec::<S2Point>::new());
        let points = &mut points_local.0;
        points.reserve(ring.len());
        for k in 0..ring.len() {
            let p = &*ring.at(k);
            let mut s2p: S2Point = [0.0; 3];
            coord_to_point(ret, p[0], p[1], &mut s2p);
            if !(*ret).is_null() {
                return;
            }
            points.push(s2p);
        }

        // is_ring_closed()
        if points.is_empty() {
            status_literal(ret, b"Ring has no vertices");
            return;
        }
        let first = ring.at(0);
        let last = ring.at(ring.len() - 1);
        if !geo_point_eq(&*first, &*last) {
            status_format(
                ret,
                c"Ring is not closed, first vertex '%1' does not equal last vertex '%2'",
                &[p_geo_point(first), p_geo_point(last)],
            );
            return;
        }

        erase_duplicate_adjacent_points(points);
        points.truncate(points.len() - 1);

        if points.len() < 3 {
            status_format(
                ret,
                c"Ring %1 must have at least 3 different vertices, %2 unique vertices were provided",
                &[p_uint(i), p_uint(points.len())],
            );
            return;
        }

        let lp = operator_new(S2LOOP_SIZE);
        {
            let mut g = Defer::new(move || operator_delete(lp, S2LOOP_SIZE));
            s2loop_c1(lp, points);
            g.disarm();
        }
        (*rings).push(lp);

        if !s2loop_is_valid(lp, err) {
            status_format(ret, c"Ring %1 is not valid: '%2'", &[p_uint(i), p_bytes(s_bytes(err))]);
            return;
        }
        s2loop_normalize(lp);

        if (*rings).len() > 1 && !s2loop_contains((*rings).at(0), lp) {
            status_format(
                ret,
                c"Secondary ring %1 not contained by first exterior ring - secondary rings must be holes in the first ring",
                &[p_uint(i)],
            );
            return;
        }
    }

    if (*rings).is_empty() {
        status_literal(ret, b"Polygon has no rings.");
        return;
    }
    if !s2polygon_is_valid_loops(rings, err) {
        status_format(ret, c"Polygon isn't valid: '%1'", &[p_bytes(s_bytes(err))]);
        return;
    }
    s2polygon_init(out, rings);
    if !s2polygon_is_normalized(out, err) {
        status_format(ret, c"Polygon is not normalized: '%1'", &[p_bytes(s_bytes(err))]);
        return;
    }
    let loops = |out: *mut u8| *fld::<RawVec<*mut u8>>(out, S2POLYGON_LOOPS);
    let num_loops = |out: *mut u8| loops(out).len() as i32;
    if s2polygon_get_last_descendant(out, 0) < num_loops(out) - 1 {
        status_literal(ret, b"Only one exterior polygon ring is allowed");
        return;
    }
    let mut i = 0i32;
    while i < num_loops(out) {
        let lp = *loops(out).at(i as usize);
        if *fld::<i32>(lp, S2LOOP_DEPTH) > 1 {
            status_format(ret, c"Polygon interior rings cannot be nested: %1", &[p_int(i as i64)]);
            return;
        }
        i += 1;
    }
}

/// The polygon visitor: `make_unique<S2Polygon>()`, then parse into a
/// temporary status moved into `m_status`.
unsafe fn region_from_polygon(this: *mut u8, polygon: *const PolyVec) -> *mut u8 {
    let poly = operator_new(S2POLYGON_SIZE);
    {
        let mut g = Defer::new(move || operator_delete(poly, S2POLYGON_SIZE));
        s2polygon_c1(poly);
        g.disarm();
    }
    let mut g = Defer::new(move || s2region_delete(poly));
    let mut st: *mut u8 = core::ptr::null_mut();
    parse_polygon_coordinates(&mut st, polygon, poly);
    status_move_assign(fld(this, GR_STATUS), &mut st);
    g.disarm();
    poly
}

unsafe fn geo_region_construct(this: *mut u8, geo: *const u8) {
    *fld::<*mut u8>(this, GR_REGION) = core::ptr::null_mut();
    *fld::<*mut u8>(this, GR_STATUS) = core::ptr::null_mut();
    let status: *mut *mut u8 = fld(this, GR_STATUS);
    let region: *mut u8 = match geo_index(geo) {
        VALUELESS => throw_bad_variant_access(),
        T_BOX => {
            let mut local = PolyVec { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut() };
            geo_box_to_polygon(&mut local, geo);
            let mut g = Defer::new(|| poly_vec_destroy(&local));
            let r = region_from_polygon(this, &local);
            g.disarm();
            poly_vec_destroy(&local);
            r
        }
        T_POLYGON => region_from_polygon(this, geo as *const PolyVec),
        T_CIRCLE => 'circle: {
            let center = &*fld::<GeoPoint>(geo, L::GeoCircle_center);
            let mut pt: S2Point = [0.0; 3];
            let mut st: *mut u8 = core::ptr::null_mut();
            coord_to_point(&mut st, center[0], center[1], &mut pt);
            status_move_assign(status, &mut st);
            if !(*status).is_null() {
                break 'circle core::ptr::null_mut();
            }
            let radius = *fld::<f64>(geo, L::GeoCircle_radius_radians);
            if radius < 0.0 || radius.is_nan() {
                status_literal(&mut st, b"The radius of a circle must be a non-negative number");
                status_move_assign(status, &mut st);
                break 'circle core::ptr::null_mut();
            }
            let mut cap = [0u64; S2CAP_SIZE / 8];
            let capp: *mut u8 = cap.as_mut_ptr().cast();
            s2cap_from_axis_angle(capp, &pt, &radius);
            let vt = (&raw const S2CAP_VTABLE as *const u8).wrapping_add(16);
            let mut g = Defer::new(move || s2region_d2(capp));
            let heap = operator_new(S2CAP_SIZE);
            g.disarm();
            *(heap as *mut *const u8) = vt;
            core::ptr::copy_nonoverlapping(capp.add(8), heap.add(8), S2CAP_SIZE - 8);
            *(capp as *mut *const u8) = vt;
            s2region_d2(capp);
            heap
        }
        T_INVALID => {
            let mut st: *mut u8 = core::ptr::null_mut();
            status_literal(&mut st, b"NULL cannot be used on the right hand side of a GEOWITHIN query");
            status_move_assign(status, &mut st);
            core::ptr::null_mut()
        }
        _ => {
            let mut st: *mut u8 = core::ptr::null_mut();
            status_literal(&mut st, b"A point cannot be used on the right hand side of GEOWITHIN query");
            status_move_assign(status, &mut st);
            core::ptr::null_mut()
        }
    };
    let old = *fld::<*mut u8>(this, GR_REGION);
    *fld::<*mut u8>(this, GR_REGION) = region;
    if !old.is_null() {
        s2region_delete(old);
    }
}

/// `GeoRegion::GeoRegion(const Geospatial&)`
#[export_name = "_ZN5realm9GeoRegionC1ERKNS_10GeospatialE"]
pub unsafe extern "C-unwind" fn geo_region_c1(this: *mut u8, geo: *const u8) {
    geo_region_construct_guarded(this, geo)
}
#[export_name = "_ZN5realm9GeoRegionC2ERKNS_10GeospatialE"]
pub unsafe extern "C-unwind" fn geo_region_c2(this: *mut u8, geo: *const u8) {
    geo_region_construct_guarded(this, geo)
}

/// The constructor with its member cleanup on unwind (`m_status` is built
/// before the visitor runs).
unsafe fn geo_region_construct_guarded(this: *mut u8, geo: *const u8) {
    let mut g = Defer::new(|| {
        let st = *fld::<*mut u8>(this, GR_STATUS);
        if !st.is_null() {
            error_info_unbind_ptr(st);
        }
    });
    geo_region_construct(this, geo);
    g.disarm();
}

/// `bool GeoRegion::contains(const std::optional<GeoPoint>&) const noexcept`
unsafe fn geo_region_contains_impl(this: *const u8, opt: *const u8) -> bool {
    if !(*fld::<*mut u8>(this, GR_STATUS)).is_null() || *opt.add(L::GeoPoint_SIZE) == 0 {
        return false;
    }
    let p = &*(opt as *const GeoPoint);
    let ll: S2LatLng = [DEG_TO_RAD * p[1], DEG_TO_RAD * p[0]];
    if !(ll[0].abs() <= core::f64::consts::FRAC_PI_2 && ll[1].abs() <= core::f64::consts::PI) {
        return false;
    }
    let mut pt: S2Point = [0.0; 3];
    s2latlng_to_point(&mut pt, &ll);
    let region = *fld::<*mut u8>(this, GR_REGION);
    let vt = *(region as *const *const u8);
    let f: unsafe extern "C-unwind" fn(*const u8, *const S2Point) -> bool =
        core::mem::transmute(*(vt.add(S2REGION_VIRTUAL_CONTAINS_POINT) as *const usize));
    f(region, &pt)
}

#[export_name = "_ZNK5realm9GeoRegion8containsERKSt8optionalINS_8GeoPointEE"]
pub unsafe extern "C-unwind" fn geo_region_contains(this: *const u8, opt: *const u8) -> bool {
    noexcept(|| geo_region_contains_impl(this, opt))
}

/// `Status GeoRegion::get_conversion_status() const noexcept`
#[export_name = "_ZNK5realm9GeoRegion21get_conversion_statusEv"]
pub unsafe extern "C" fn geo_region_get_conversion_status(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    let st = *fld::<*mut u8>(this, GR_STATUS);
    if !st.is_null() {
        (*(st.add(L::StatusErrorInfo_m_refs) as *const AtomicU32)).fetch_add(1, Ordering::SeqCst);
    }
    *ret = st;
    ret
}

/// `GeoRegion& Geospatial::get_region() const`
#[export_name = "_ZNK5realm10Geospatial10get_regionEv"]
pub unsafe extern "C-unwind" fn geospatial_get_region(this: *const u8) -> *mut u8 {
    let slot = fld::<*mut u8>(this, L::Geospatial_m_region);
    if (*slot).is_null() {
        let r = operator_new(L::GeoRegion_SIZE);
        {
            let mut g = Defer::new(move || operator_delete(r, L::GeoRegion_SIZE));
            geo_region_c1(r, this);
            g.disarm();
        }
        let old = *slot;
        *slot = r;
        if !old.is_null() {
            geo_region_destroy(old);
            operator_delete(old, L::GeoRegion_SIZE);
        }
    }
    *slot
}

/// `Status Geospatial::is_valid() const noexcept`
#[export_name = "_ZNK5realm10Geospatial8is_validEv"]
pub unsafe extern "C-unwind" fn geospatial_is_valid(ret: *mut *mut u8, this: *const u8) -> *mut *mut u8 {
    noexcept(|| match geospatial_get_type(this) as u32 {
        T_BOX | T_POLYGON | T_CIRCLE => {
            let region = geospatial_get_region(this);
            geo_region_get_conversion_status(ret, region);
        }
        _ => *ret = core::ptr::null_mut(),
    });
    ret
}

/// `bool Geospatial::contains(const GeoPoint&) const noexcept`
#[export_name = "_ZNK5realm10Geospatial8containsERKNS_8GeoPointE"]
pub unsafe extern "C-unwind" fn geospatial_contains(this: *const u8, point: *const GeoPoint) -> bool {
    noexcept(|| {
        let region = geospatial_get_region(this);
        let mut opt = [0u64; 4];
        core::ptr::copy_nonoverlapping(point as *const u8, opt.as_mut_ptr().cast(), L::GeoPoint_SIZE);
        opt[3] = 1;
        geo_region_contains_impl(region, opt.as_ptr().cast())
    })
}

// ---------------------------------------------------------------------------
// Links to embedded GeoPoint objects
// ---------------------------------------------------------------------------

const TYPE_COL: &[u8] = b"type";
const COORDS_COL: &[u8] = b"coordinates";
const NO_COL: i64 = i64::MAX;

/// `ColKey Table::get_column_key(StringData name) const`
#[export_name = "_ZNK5realm5Table14get_column_keyENS_10StringDataE"]
pub unsafe extern "C" fn table_get_column_key(t: *const u8, name: StringData) -> i64 {
    let spec_ndx = find_first(t.add(L::Table_m_spec + L::Spec_m_names), name, 0, usize::MAX);
    if spec_ndx == usize::MAX {
        return NO_COL;
    }
    let s2l = *fld::<*const u32>(t, L::Table_m_spec_ndx2leaf_ndx);
    let leaf = *s2l.add(spec_ndx) as usize;
    let l2c = *fld::<*const i64>(t, L::Table_m_leaf_ndx2colkey);
    *l2c.add(leaf)
}

/// `obj.get_table()->get_column_key(name)`
unsafe fn obj_column_key(obj: *const u8, name: &[u8]) -> i64 {
    let tr = *(obj.add(L::Obj_m_table) as *const TableRefRepr);
    table_get_column_key(table_ref_arrow(&tr), sd(name))
}

const COL_TYPE_MASK: i64 = 0x3f0000;
const COL_TYPE_STRING: i64 = 2 << 16;
const COL_TYPE_DOUBLE: i64 = 10 << 16;
const COL_TYPE_LINK: i64 = 12 << 16;
const COL_ATTR_COLLECTION: i64 = 0x38000000;
const COL_ATTR_LIST: i64 = 0x8000000;
const TABLE_TYPE_EMBEDDED: u8 = 1;

/// `bool Geospatial::is_geospatial(const TableRef table, ColKey link_col)`
#[export_name = "_ZN5realm10Geospatial13is_geospatialENS_8TableRefENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn geospatial_is_geospatial(t: *mut u8, version: u64, col: i64) -> bool {
    let table = TableRefRepr { m_table: t, m_instance_version: version };
    if !const_table_ref_bool(&table) || col == NO_COL {
        return false;
    }
    table_ref_arrow(&table); // table->is_link_type(...) is static
    if col & COL_TYPE_MASK != COL_TYPE_LINK {
        return false;
    }
    let target = table_get_link_target(table_ref_arrow(&table), col);
    if !const_table_ref_bool(&target) || *table_ref_arrow(&target).add(L::Table_m_table_type) != TABLE_TYPE_EMBEDDED {
        return false;
    }
    let type_col = table_get_column_key(table_ref_arrow(&target), sd(TYPE_COL));
    if type_col == NO_COL || type_col & COL_ATTR_COLLECTION != 0 || type_col & COL_TYPE_MASK != COL_TYPE_STRING {
        return false;
    }
    let coords_col = table_get_column_key(table_ref_arrow(&target), sd(COORDS_COL));
    if coords_col == NO_COL || coords_col & COL_ATTR_LIST == 0 || coords_col & COL_TYPE_MASK != COL_TYPE_DOUBLE {
        return false;
    }
    true
}

/// `type_is_valid(str)`: case-insensitive "point".
fn type_is_valid(s: StringData) -> bool {
    if s.size != 5 {
        return false;
    }
    let b = unsafe { core::slice::from_raw_parts(s.data, 5) };
    b.iter().zip(b"POINT").all(|(&c, &u)| c & 0xdf == u)
}

type LstObj = CxxObj<{ L::LstDouble_SIZE / 8 }>;

unsafe fn lst_dtor(p: *mut u8) {
    lst_d1(p)
}

/// Reads the point stored in the list `coords` (at least 2 entries).
unsafe fn read_point(lst: *mut u8, size: usize) -> GeoPoint {
    if size > 2 {
        let a = lst_get(lst, 0);
        let b = lst_get(lst, 1);
        let c = lst_get(lst, 2);
        [a, b, c]
    } else {
        let a = lst_get(lst, 0);
        let b = lst_get(lst, 1);
        [a, b, f64::NAN]
    }
}

/// `std::optional<GeoPoint> Geospatial::point_from_obj(const Obj&, ColKey type_col, ColKey coords_col)`
/// (engaged flag at +0x18).
#[export_name = "_ZN5realm10Geospatial14point_from_objERKNS_3ObjENS_6ColKeyES4_"]
pub unsafe extern "C-unwind" fn geospatial_point_from_obj(ret: *mut u8, obj: *const u8, mut type_col: i64, mut coords_col: i64) -> *mut u8 {
    if type_col == NO_COL {
        type_col = obj_column_key(obj, TYPE_COL);
    }
    if coords_col == NO_COL {
        coords_col = obj_column_key(obj, COORDS_COL);
    }
    if !type_is_valid(obj_get_string(obj, type_col)) {
        *ret.add(L::GeoPoint_SIZE) = 0;
        return ret;
    }
    let mut lst = LstObj::new();
    lst_c1(lst.ptr(), obj, coords_col);
    lst.constructed(lst_dtor);
    let size = lst_size(lst.ptr());
    if size < 2 {
        *ret.add(L::GeoPoint_SIZE) = 0;
    } else {
        *(ret as *mut GeoPoint) = read_point(lst.ptr(), size);
        *ret.add(L::GeoPoint_SIZE) = 1;
    }
    lst.destroy();
    ret
}

/// Writes `Geospatial{}` / `Geospatial(point)` into uninitialized `ret`.
unsafe fn set_monostate(ret: *mut u8) {
    *fld::<u32>(ret, L::Geospatial_m_index) = T_INVALID;
    *fld::<*mut u8>(ret, L::Geospatial_m_region) = core::ptr::null_mut();
}

/// `Geospatial Geospatial::from_link(const Obj& link)`
#[export_name = "_ZN5realm10Geospatial9from_linkERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn geospatial_from_link(ret: *mut u8, link: *const u8) -> *mut u8 {
    let tr = *(link.add(L::Obj_m_table) as *const TableRefRepr);
    if tr.m_table.is_null() && tr.m_instance_version == 0 {
        set_monostate(ret);
        return ret;
    }
    let type_col = obj_column_key(link, TYPE_COL);
    let coords_col = obj_column_key(link, COORDS_COL);
    if type_col == NO_COL || coords_col == NO_COL || !type_is_valid(obj_get_string(link, type_col)) {
        set_monostate(ret);
        return ret;
    }
    let mut lst = LstObj::new();
    lst_c1(lst.ptr(), link, coords_col);
    lst.constructed(lst_dtor);
    let size = lst_size(lst.ptr());
    if size < 2 {
        set_monostate(ret);
    } else {
        *(ret as *mut GeoPoint) = read_point(lst.ptr(), size);
        *fld::<u32>(ret, L::Geospatial_m_index) = T_POINT;
        *fld::<*mut u8>(ret, L::Geospatial_m_region) = core::ptr::null_mut();
    }
    lst.destroy();
    ret
}

/// `throw InvalidArgument(ErrorCodes::TypeMismatch, util::format("Property %1 doesn't exist", name))`
#[cold]
unsafe fn throw_missing_property(name: &[u8]) -> ! {
    use crate::exceptions::InvalidArgument as C;
    unsafe extern "C" fn d1(p: *mut u8) {
        C::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let arg = p_string_data(sd(name));
    let mut msg_obj = StdStringObj::new();
    let msg = local_string(&mut msg_obj, |p| format_into(p, c"Property %1 doesn't exist", &[arg]));
    crate::exceptions::invalid_argument_c1(pe.ptr(), code::TypeMismatch, s_len(msg), s_ptr(msg));
    msg_obj.destroy();
    pe.throw(C::TI.as_ptr().cast(), d1)
}

/// `throw IllegalOperation(util::format("Attempting to store a '%1' in  class '%2' ..."))`
#[cold]
unsafe fn throw_store_non_point(this: *const u8, link: *const u8) -> ! {
    use crate::exceptions::IllegalOperation as C;
    unsafe extern "C" fn d1(p: *mut u8) {
        C::d1(p)
    }
    let pe = PendingException::new(L::Exception_SIZE);
    let tr = *(link.add(L::Obj_m_table) as *const TableRefRepr);
    let class_name = table_get_class_name(table_ref_arrow(&tr));
    let mut t_obj = StdStringObj::new();
    let t = local_string(&mut t_obj, |p| {
        geospatial_get_type_string(p, this);
    });
    let a2 = p_string_data(class_name);
    let a1 = p_bytes(s_bytes(t));
    let mut msg_obj = StdStringObj::new();
    let msg = local_string(&mut msg_obj, |p| {
        format_into(
            p,
            c"Attempting to store a '%1' in  class '%2' but the only Geospatial type currently supported for storage is 'Point'",
            &[a1, a2],
        )
    });
    crate::exceptions::logic_error_c1(pe.ptr(), code::IllegalOperation, s_len(msg), s_ptr(msg));
    *(pe.ptr() as *mut *const u8) = (C::VTABLE.as_ptr() as *const u8).wrapping_add(16);
    msg_obj.destroy();
    t_obj.destroy();
    pe.throw(C::TI.as_ptr().cast(), d1)
}

/// `void Geospatial::assign_to(Obj& link) const`
#[export_name = "_ZNK5realm10Geospatial9assign_toERNS_3ObjE"]
pub unsafe extern "C-unwind" fn geospatial_assign_to(this: *const u8, link: *mut u8) {
    let type_col = obj_column_key(link, TYPE_COL);
    if type_col == NO_COL {
        throw_missing_property(TYPE_COL);
    }
    let coords_col = obj_column_key(link, COORDS_COL);
    if coords_col == NO_COL {
        throw_missing_property(COORDS_COL);
    }
    let ty = geospatial_get_type(this) as u32;
    if ty == T_INVALID {
        obj_remove(link);
        return;
    }
    if ty != T_POINT {
        throw_store_non_point(this, link);
    }
    let point = *(this as *const GeoPoint);
    {
        let mut t_obj = StdStringObj::new();
        let t = local_string(&mut t_obj, |p| {
            geospatial_get_type_string(p, this);
        });
        obj_set_string(link, type_col, sd(s_bytes(t)), false);
        t_obj.destroy();
    }
    let mut lst = LstObj::new();
    lst_c1(lst.ptr(), link, coords_col);
    lst.constructed(lst_dtor);
    let l = lst.ptr();
    let existing = lst_size(l);
    let has_altitude = !point[2].is_nan();
    if existing >= 1 {
        lst_set(l, 0, point[0]);
    } else {
        lst_insert(l, lst_size(l), point[0]);
    }
    if existing >= 2 {
        lst_set(l, 1, point[1]);
    } else {
        lst_insert(l, lst_size(l), point[1]);
    }
    if has_altitude {
        if existing >= 3 {
            lst_set(l, 2, point[2]);
        } else {
            lst_insert(l, lst_size(l), point[2]);
        }
    } else if existing >= 3 {
        lst_remove(l, 2, lst_size(l));
    }
    lst.destroy();
}
