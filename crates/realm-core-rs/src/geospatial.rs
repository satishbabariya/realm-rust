//! `realm/geospatial.cpp`: `Geospatial`, `GeoRegion`, `GeoBox`, and the GeoJSON
//! polygon validation that turns a `GeoPolygon` into an `S2Polygon`.
//!
//! The S2 library stays C++: every S2 call here is out of line in the oracle
//! too, so they are bound by their mangled names (`s2.rs`).

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

mod s2;
mod s2_logger;

pub(crate) use self::s2_logger::release_loggers;

use crate::throw::{Class, throw_foreign};
use core::cell::UnsafeCell;
use core::ffi::CStr;
use core::mem::{offset_of, ManuallyDrop, MaybeUninit};

use s2::{PolygonBox, Region, S2Loop, S2Point, S2Polygon};

use crate::error::noexcept;
use crate::abi::layout as L;
use crate::collection_parent::elem::F64;
use crate::cxx::with_string;
use crate::error_codes::code;
use crate::libstdcxx::{CxxBox, LocalVec, Movable, StdString, StdVec};
use crate::lst::Lst;
use crate::obj::{get_t_string as obj_get_string, Obj};
use crate::status::Status;
use crate::table::{Table, COLKEY_NULL};
use crate::printable::Print;
use crate::to_string::{format_into, with_built_string, with_format, OStream};
use crate::types::{Printable, StringData};

// ---------------------------------------------------------------------------
// The shapes
// ---------------------------------------------------------------------------

/// `GeoPoint`, in degrees. The altitude is NaN if there is none.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GeoPoint {
    pub(crate) longitude: f64,
    pub(crate) latitude: f64,
    pub(crate) altitude: f64,
}

/// `GeoBox`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GeoBox {
    lo: GeoPoint,
    hi: GeoPoint,
}

/// `GeoCircle`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GeoCircle {
    radius_radians: f64,
    center: GeoPoint,
}

/// `std::vector<GeoPoint>`, one ring of a polygon.
pub(crate) type Ring = StdVec<GeoPoint>;
/// `std::vector<std::vector<GeoPoint>>`
pub(crate) type Rings = StdVec<Ring>;
// SAFETY: a ring's three pointers point into its own heap buffer, never into
// the `StdVec` itself, so a ring can move as Rust moves it.
unsafe impl Movable for Ring {}

/// `GeoPolygon`, which owns its rings.
#[repr(transparent)]
pub struct GeoPolygon {
    points: Rings,
}
// SAFETY: as for a ring.
unsafe impl Movable for GeoPolygon {}

const _: () = {
    assert!(size_of::<GeoPoint>() == L::GeoPoint_SIZE);
    assert!(offset_of!(GeoPoint, longitude) == L::GeoPoint_longitude);
    assert!(offset_of!(GeoPoint, latitude) == L::GeoPoint_latitude);
    assert!(offset_of!(GeoPoint, altitude) == L::GeoPoint_altitude);
    assert!(size_of::<GeoBox>() == L::GeoBox_SIZE);
    assert!(offset_of!(GeoBox, lo) == L::GeoBox_lo && offset_of!(GeoBox, hi) == L::GeoBox_hi);
    assert!(size_of::<GeoCircle>() == L::GeoCircle_SIZE);
    assert!(offset_of!(GeoCircle, radius_radians) == L::GeoCircle_radius_radians);
    assert!(offset_of!(GeoCircle, center) == L::GeoCircle_center);
    assert!(size_of::<GeoPolygon>() == L::GeoPolygon_SIZE && offset_of!(GeoPolygon, points) == L::GeoPolygon_points);
};

impl PartialEq for GeoPoint {
    /// `operator==`: a NaN is equal to a NaN.
    fn eq(&self, other: &Self) -> bool {
        let same = |a: f64, b: f64| a == b || (a.is_nan() && b.is_nan());
        same(self.longitude, other.longitude)
            && same(self.latitude, other.latitude)
            && same(self.altitude, other.altitude)
    }
}

impl GeoPoint {
    fn flat(longitude: f64, latitude: f64) -> Self {
        GeoPoint { longitude, latitude, altitude: f64::NAN }
    }

    /// Calls `f` with the coordinates as text, like `[1, 2]`.
    fn with_text<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        let coordinates = [self.longitude, self.latitude, self.altitude].map(Printable::double);
        if self.altitude.is_nan() {
            with_format(c"[%1, %2]", &coordinates[..2], f) // Throws
        } else {
            with_format(c"[%1, %2, %3]", &coordinates, f) // Throws
        }
    }

    /// `Printable(const GeoPoint&)`: prints `Geospatial(point)`.
    fn printable(&self) -> Printable<'_> {
        Printable::Value(self)
    }
}

impl GeoPolygon {
    fn rings(&self) -> &[Ring] {
        self.points.as_slice()
    }

    /// `polygon_str`
    ///
    /// # Safety
    /// `ret` must be writable for a `std::string`, which must stay in place.
    unsafe fn to_string(&self, ret: *mut StdString) {
        with_string(b"", |points| {
            for (ndx, ring) in self.rings().iter().enumerate() {
                if ndx != 0 {
                    points.append(b", "); // Throws
                }
                points.append(b"{"); // Throws
                for (ndx, point) in ring.as_slice().iter().enumerate() {
                    let separator: &[u8] = if ndx == 0 { b"" } else { b", " };
                    point.with_text(|point| {
                        let args = [separator, point].map(Printable::bytes);
                        with_format(c"%1%2", &args, |text| points.append(text)) // Throws
                    });
                }
                points.append(b"}"); // Throws
            }
            // SAFETY: same contract.
            unsafe { format_into(ret, c"GeoPolygon(%1)", &[Printable::bytes(points.as_bytes())]) } // Throws
        })
    }
}

impl Drop for GeoPolygon {
    fn drop(&mut self) {
        self.points.as_mut_slice().iter_mut().for_each(StdVec::free);
        self.points.free();
    }
}

impl GeoBox {
    /// `to_polygon()`
    fn to_polygon(self) -> GeoPolygon {
        let GeoBox { lo, hi } = self;
        let (top_left, bottom_right) =
            (GeoPoint::flat(lo.longitude, hi.latitude), GeoPoint::flat(hi.longitude, lo.latitude));
        let corners = [lo, top_left, hi, bottom_right, lo];
        let make_ring = || {
            let mut ring = LocalVec::new();
            ring.reserve(corners.len()); // Throws
            corners.iter().for_each(|&corner| ring.push(corner));
            ring
        };
        // The initializer list of C++ has a ring that the vector copies.
        let _temporary = make_ring(); // Throws
        let mut polygon = GeoPolygon { points: StdVec::EMPTY };
        polygon.points.reserve(1); // Throws
        polygon.points.push(make_ring().into_inner()); // Throws
        polygon
    }

}

/// A C++ `std::optional<T>`.
#[repr(C)]
pub struct Optional<T: Copy> {
    value: MaybeUninit<T>,
    engaged: bool,
}

impl<T: Copy> Optional<T> {
    fn get(&self) -> Option<T> {
        // SAFETY: there is a value if the flag is set.
        self.engaged.then(|| unsafe { self.value.assume_init() })
    }

    /// # Safety
    /// `this` must be writable. The bytes of a missing value are not written.
    unsafe fn write(this: *mut Self, value: Option<T>) -> *mut Self {
        // SAFETY: same contract.
        unsafe {
            (&raw mut (*this).engaged).write(value.is_some());
            if let Some(value) = value {
                (&raw mut (*this).value).write(MaybeUninit::new(value));
            }
        }
        this
    }
}

// ---------------------------------------------------------------------------
// Statuses
// ---------------------------------------------------------------------------

/// `Status(ErrorCodes::InvalidQueryArg, message)`
fn invalid(message: &[u8]) -> Status {
    Status::new(code::InvalidQueryArg, message) // Throws
}

/// `Status(ErrorCodes::InvalidQueryArg, util::format(fmt, args...))`
fn invalid_format(fmt: &CStr, args: &[Printable]) -> Status {
    Status::format(code::InvalidQueryArg, fmt, args) // Throws
}

// ---------------------------------------------------------------------------
// Geospatial
// ---------------------------------------------------------------------------

/// `mpark::variant<mpark::monostate, GeoPoint, GeoBox, GeoPolygon, GeoCircle>`, without the index.
#[repr(C)]
union Value {
    none: (),
    point: GeoPoint,
    r#box: GeoBox,
    polygon: ManuallyDrop<GeoPolygon>,
    circle: GeoCircle,
}

/// `Geospatial::Type`, which is the index in the variant.
#[derive(Clone, Copy, PartialEq)]
#[repr(u32)]
enum Type {
    Invalid,
    Point,
    Box,
    Polygon,
    Circle,
}
/// The index of a variant that has no value.
const VALUELESS: u32 = u32::MAX;

/// A C++ `Geospatial`: a shape, and the region for it once that is needed.
#[repr(C)]
pub struct Geospatial {
    value: Value,
    index: u32,
    region: UnsafeCell<Option<CxxBox<GeoRegion>>>,
}
const _: () = {
    assert!(size_of::<Geospatial>() == L::Geospatial_SIZE);
    assert!(offset_of!(Geospatial, value) == 0);
    assert!(offset_of!(Geospatial, index) == L::Geospatial_m_index);
    assert!(offset_of!(Geospatial, region) == L::Geospatial_m_region);
};

/// What a [`Geospatial`] has.
enum Shape<'a> {
    Invalid,
    Point(&'a GeoPoint),
    Box(&'a GeoBox),
    Polygon(&'a GeoPolygon),
    Circle(&'a GeoCircle),
}

impl Geospatial {
    fn new(value: Value, r#type: Type) -> Self {
        Geospatial { value, index: r#type as u32, region: UnsafeCell::new(None) }
    }

    /// `Geospatial(GeoPoint)`, or `Geospatial()` without one.
    fn from_point(point: Option<GeoPoint>) -> Self {
        match point {
            Some(point) => Self::new(Value { point }, Type::Point),
            None => Self::new(Value { none: () }, Type::Invalid),
        }
    }

    pub(crate) fn of_box(lo: GeoPoint, hi: GeoPoint) -> Self {
        Self::new(Value { r#box: GeoBox { lo, hi } }, Type::Box)
    }

    pub(crate) fn of_circle(center: GeoPoint, radius_radians: f64) -> Self {
        Self::new(Value { circle: GeoCircle { radius_radians, center } }, Type::Circle)
    }

    pub(crate) fn of_polygon<R: AsRef<[GeoPoint]>>(rings: impl Iterator<Item = R>) -> Self {
        let mut points = LocalVec::new();
        for ring in rings {
            let mut copy = LocalVec::new();
            ring.as_ref().iter().for_each(|&point| copy.push(point)); // Throws
            points.push(copy.into_inner()); // Throws
        }
        let polygon = core::mem::ManuallyDrop::new(GeoPolygon { points: points.into_inner() });
        Self::new(Value { polygon }, Type::Polygon)
    }

    /// The value, or `None` if the variant has lost it.
    fn shape(&self) -> Option<Shape<'_>> {
        const POINT: u32 = Type::Point as u32;
        const BOX: u32 = Type::Box as u32;
        const POLYGON: u32 = Type::Polygon as u32;
        const CIRCLE: u32 = Type::Circle as u32;
        // SAFETY: the index says which value there is.
        unsafe {
            Some(match self.index {
                VALUELESS => return None,
                POINT => Shape::Point(&self.value.point),
                BOX => Shape::Box(&self.value.r#box),
                POLYGON => Shape::Polygon(&self.value.polygon),
                CIRCLE => Shape::Circle(&self.value.circle),
                _ => Shape::Invalid,
            })
        }
    }

    /// The value. Throws `mpark::bad_variant_access` if the variant has lost it.
    fn visit(&self) -> Shape<'_> {
        self.shape().unwrap_or_else(|| throw_foreign(Class::StdException, b"bad_variant_access")) // Throws
    }

    /// `to_string()`
    ///
    /// # Safety
    /// `ret` must be writable for a `std::string`, which must stay in place.
    unsafe fn to_string(&self, ret: *mut StdString) {
        // SAFETY: same contract.
        unsafe {
            // Throws
            match self.visit() {
                Shape::Invalid => StdString::construct_from(ret, b"NULL"),
                Shape::Point(point) => {
                    point.with_text(|point| format_into(ret, c"GeoPoint(%1)", &[Printable::bytes(point)]))
                }
                Shape::Box(r#box) => r#box.to_polygon().to_string(ret),
                Shape::Polygon(polygon) => polygon.to_string(ret),
                Shape::Circle(circle) => circle.center.with_text(|center| {
                    let args = [Printable::bytes(center), Printable::double(circle.radius_radians)];
                    format_into(ret, c"GeoCircle(%1, %2)", &args)
                }),
            }
        }
    }

    /// `out << *this`
    pub(crate) fn print(&self, out: &mut OStream) {
        // SAFETY: this constructs the string.
        unsafe {
            with_built_string(|string| self.to_string(string), |text| _ = out.write(text)); // Throws
        }
    }

    /// `get_region()`, which makes the region the first time.
    fn region(&self) -> &GeoRegion {
        // SAFETY: a region is written once, when nothing refers to it, and only this function uses the cell
        // of a value that is not being destroyed.
        unsafe {
            if (*self.region.get()).is_none() {
                let region = CxxBox::construct(|region: *mut GeoRegion| region.write(GeoRegion::new(self))); // Throws
                self.region.get().write(Some(region));
            }
            (*self.region.get()).as_ref().expect("the region is made")
        }
    }

    /// `is_valid()`: the reason if there is no region for this value.
    pub(crate) fn status(&self) -> Status {
        match self.shape() {
            Some(Shape::Box(_) | Shape::Polygon(_) | Shape::Circle(_)) => self.region().status.clone(),
            _ => Status::OK,
        }
    }
}

impl Drop for Geospatial {
    fn drop(&mut self) {
        *self.region.get_mut() = None;
        if self.index == Type::Polygon as u32 {
            // SAFETY: the index says that there is a polygon, which is not used again.
            unsafe { ManuallyDrop::drop(&mut self.value.polygon) }
        }
    }
}

// ---------------------------------------------------------------------------
// GeoRegion
// ---------------------------------------------------------------------------

/// A C++ `GeoRegion`: the S2 region for a shape, or the reason why there is none.
#[repr(C)]
pub struct GeoRegion {
    region: Option<Region>,
    status: Status,
}
const _: () = assert!(size_of::<GeoRegion>() == L::GeoRegion_SIZE && offset_of!(GeoRegion, region) == 0);

/// `coord_to_point(lng, lat, out)`: checks the coordinates.
fn coord_to_point(point: &GeoPoint) -> Result<S2Point, Status> {
    let GeoPoint { longitude, latitude, .. } = *point;
    if longitude.abs() <= 180.0 && latitude.abs() <= 90.0 {
        return Ok(s2::LatLng::from_degrees(latitude, longitude).normalized().to_point());
    }
    let args = [longitude, latitude].map(Printable::double);
    Err(invalid_format(c"Longitude/latitude is out of bounds, lng: %1 lat: %2", &args)) // Throws
}

/// The loops that S2 has not taken over, which this deletes.
struct Loops<'a>(&'a mut StdVec<*mut S2Loop>);

impl Loops<'_> {
    fn first(&self) -> &S2Loop {
        // SAFETY: the loops are valid until this is dropped.
        unsafe { &*self.0.as_slice()[0] }
    }
}

impl Drop for Loops<'_> {
    fn drop(&mut self) {
        // SAFETY: the vector owns its loops, which are not used again.
        self.0.as_slice().iter().for_each(|&s2_loop| unsafe { drop(Region::from_raw(s2_loop)) });
    }
}

/// The body of the loop over the rings in `parse_polygon_coordinates`: makes and checks one loop.
fn parse_ring(ndx: usize, ring: &[GeoPoint], loops: &mut Loops, err: &mut StdString) -> Result<(), Status> {
    let ndx_arg = Printable::uint(ndx as u64);
    let mut points = LocalVec::<S2Point>::new();
    points.reserve(ring.len()); // Throws
    for point in ring {
        points.push(coord_to_point(point)?); // Throws
    }

    let (Some(first), Some(last)) = (ring.first(), ring.last()) else {
        return Err(invalid(b"Ring has no vertices")); // Throws
    };
    if first != last {
        let fmt = c"Ring is not closed, first vertex '%1' does not equal last vertex '%2'";
        return Err(invalid_format(fmt, &[first.printable(), last.printable()])); // Throws
    }

    remove_adjacent_duplicates(&mut points.0);
    points.pop();
    if points.len() < 3 {
        let fmt = c"Ring %1 must have at least 3 different vertices, %2 unique vertices were provided";
        return Err(invalid_format(fmt, &[ndx_arg, Printable::uint(points.len() as u64)])); // Throws
    }

    let s2_loop = S2Loop::new(&points.0).into_raw(); // Throws
    loops.0.push(s2_loop);
    // SAFETY: `loops` owns the loop, and uses it only for its first one.
    let s2_loop = unsafe { &mut *s2_loop };
    if !s2_loop.is_valid(err) {
        let args = [ndx_arg, Printable::bytes(err.as_bytes())];
        return Err(invalid_format(c"Ring %1 is not valid: '%2'", &args)); // Throws
    }
    s2_loop.normalize();
    let s2_loop = &*s2_loop;
    if ndx > 0 && !loops.first().contains(s2_loop) {
        let fmt = c"Secondary ring %1 not contained by first exterior ring - \
                    secondary rings must be holes in the first ring";
        return Err(invalid_format(fmt, &[ndx_arg])); // Throws
    }
    Ok(())
}

/// `points.erase(std::unique(points.begin(), points.end()), points.end())`
fn remove_adjacent_duplicates(points: &mut StdVec<S2Point>) {
    let slice = points.as_mut_slice();
    let mut len = slice.len().min(1);
    for ndx in 1..slice.len() {
        if slice[len - 1] != slice[ndx] {
            slice[len] = slice[ndx];
            len += 1;
        }
    }
    points.truncate(len);
}

/// `parse_polygon_coordinates(polygon, out)`: gives the rings to `out`, and checks them.
fn parse_polygon(polygon: &GeoPolygon, out: &mut S2Polygon) -> Result<(), Status> {
    let mut loops = LocalVec::<*mut S2Loop>::new();
    loops.reserve(polygon.rings().len()); // Throws
    with_string(b"", |err| {
        let mut loops = Loops(&mut loops.0);
        for (ndx, ring) in polygon.rings().iter().enumerate() {
            parse_ring(ndx, ring.as_slice(), &mut loops, err)?; // Throws
        }
        if loops.0.is_empty() {
            return Err(invalid(b"Polygon has no rings.")); // Throws
        }
        // SAFETY: the loops are valid, and `out` owns them after `init`, which clears the vector.
        unsafe {
            if !S2Polygon::are_loops_valid(loops.0, err) {
                return Err(invalid_format(c"Polygon isn't valid: '%1'", &[Printable::bytes(err.as_bytes())])); // Throws
            }
            out.init(loops.0); // Throws
        }
        if !out.is_normalized(err) {
            let args = [Printable::bytes(err.as_bytes())];
            return Err(invalid_format(c"Polygon is not normalized: '%1'", &args)); // Throws
        }
        if out.last_descendant_of_first() + 1 < out.loops().len() as i32 {
            return Err(invalid(b"Only one exterior polygon ring is allowed")); // Throws
        }
        match out.loops().position(|s2_loop| s2_loop.depth() > 1) {
            Some(ndx) => {
                let ndx = Printable::int(ndx as i64);
                Err(invalid_format(c"Polygon interior rings cannot be nested: %1", &[ndx])) // Throws
            }
            None => Ok(()),
        }
    })
}

impl GeoRegion {
    /// `GeoRegion(const Geospatial&)`
    fn new(geo: &Geospatial) -> Self {
        let failed = |status| GeoRegion { region: None, status };
        // Throws
        match geo.visit() {
            Shape::Invalid => failed(invalid(b"NULL cannot be used on the right hand side of a GEOWITHIN query")),
            Shape::Point(_) => failed(invalid(b"A point cannot be used on the right hand side of GEOWITHIN query")),
            Shape::Box(r#box) => Self::from_polygon(&r#box.to_polygon()),
            Shape::Polygon(polygon) => Self::from_polygon(polygon),
            Shape::Circle(&GeoCircle { radius_radians, center }) => match coord_to_point(&center) {
                Err(status) => failed(status),
                Ok(_) if radius_radians < 0.0 || radius_radians.is_nan() => {
                    failed(invalid(b"The radius of a circle must be a non-negative number"))
                }
                Ok(center) => GeoRegion { region: Some(Region::cap(&center, radius_radians)), status: Status::OK },
            },
        }
    }

    /// A polygon that is not valid is kept with the reason, as in C++.
    fn from_polygon(polygon: &GeoPolygon) -> Self {
        let mut region = PolygonBox::new(); // Throws
        let status = parse_polygon(polygon, &mut region).err().unwrap_or(Status::OK); // Throws
        GeoRegion { region: Some(region.into_region()), status }
    }

    /// `contains(point)`
    fn contains(&self, point: Option<GeoPoint>) -> bool {
        let (Some(point), Some(region), true) = (point, &self.region, self.status.is_ok()) else { return false };
        let place = s2::LatLng::from_degrees(point.latitude, point.longitude);
        place.is_valid() && region.contains(&place.to_point())
    }
}

impl Drop for GeoRegion {
    fn drop(&mut self) {
        // C++ destroys the last member first.
        self.status = Status::OK;
    }
}

// ---------------------------------------------------------------------------
// Links to embedded objects with a point
// ---------------------------------------------------------------------------

/// The key of the column with this name, or [`COLKEY_NULL`].
fn column_key(table: &Table, name: &[u8]) -> i64 {
    table.column_key(StringData { data: name.as_ptr(), size: name.len() })
}
const TYPE_COL: &[u8] = b"type";
const COORDS_COL: &[u8] = b"coordinates";

/// `type_is_valid(str)`: whether the type of an object is `Point`, in any case.
///
/// # Safety
/// The column must be one of strings in the table of the object.
unsafe fn is_point(obj: &Obj, type_col: i64) -> bool {
    // SAFETY: same contract. The string is used before the object changes.
    unsafe { obj_get_string(obj, type_col).as_bytes() }.is_some_and(|r#type| r#type.eq_ignore_ascii_case(b"point"))
}

/// The point in an object, or `None` if it does not have at least two coordinates.
///
/// # Safety
/// The columns must be one of strings and one of lists of doubles in the table of the object.
unsafe fn read_point(obj: &Obj, type_col: i64, coords_col: i64) -> Option<GeoPoint> {
    // SAFETY: same contract.
    if !unsafe { is_point(obj, type_col) } {
        return None;
    }
    Lst::<F64>::with_owner(obj, coords_col, |coords| {
        let len = coords.len(); // Throws
        (len >= 2).then(|| GeoPoint {
            longitude: coords.get(0),
            latitude: coords.get(1),
            altitude: if len > 2 { coords.get(2) } else { f64::NAN },
        }) // Throws
    }) // Throws
}

// ---------------------------------------------------------------------------
// The C++ names
// ---------------------------------------------------------------------------

/// `Geospatial::Type Geospatial::get_type() const noexcept`
pub extern "C" fn geospatial_get_type(this: &Geospatial) -> u8 {
    this.index as u8
}
/// `~Geospatial()` for callers that have untyped storage.
///
/// # Safety
/// `this` must be a value that is not used again.
pub(crate) unsafe fn geospatial_destroy(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { this.cast::<Geospatial>().drop_in_place() }
}
impl Print for Geospatial {
    fn print(&self, out: &mut OStream) {
        Geospatial::print(self, out); // Throws
    }
}

/// `GeoRegion::GeoRegion(const Geospatial&)`
///
/// # Safety
/// `this` must be writable.
pub unsafe fn geo_region_c1(this: *mut GeoRegion, geo: &Geospatial) {
    // SAFETY: same contract.
    unsafe { this.write(GeoRegion::new(geo)) } // Throws
}
/// `~GeoRegion()`
///
/// # Safety
/// `this` must be a region that is not used again.
pub unsafe fn geo_region_d1(this: *mut GeoRegion) {
    // SAFETY: same contract.
    unsafe { this.drop_in_place() }
}
/// `bool GeoRegion::contains(const std::optional<GeoPoint>&) const noexcept`
pub fn geo_region_contains(this: &GeoRegion, point: &Optional<GeoPoint>) -> bool {
    noexcept(|| this.contains(point.get()))
}
/// `Status GeoRegion::get_conversion_status() const noexcept`
///
/// # Safety
/// `ret` must be writable.
pub unsafe extern "C" fn geo_region_get_conversion_status(ret: *mut Status, this: &GeoRegion) -> *mut Status {
    // SAFETY: same contract.
    unsafe { ret.write(this.status.clone()) };
    ret
}

/// `ColKey Table::get_column_key(StringData name) const`
///
/// # Safety
/// `table` must be an attached table, and the name must be readable.
pub unsafe extern "C" fn table_get_column_key(table: *const u8, name: StringData) -> i64 {
    // SAFETY: same contract.
    unsafe { Table::from_ptr(table) }.column_key(name)
}
/// `std::optional<GeoPoint> Geospatial::point_from_obj(const Obj&, ColKey type_col, ColKey coords_col)`
///
/// # Safety
/// `ret` must be writable. The columns must be of the types for a point, or null to find them.
pub unsafe fn geospatial_point_from_obj(
    ret: *mut Optional<GeoPoint>,
    obj: &Obj,
    type_col: i64,
    coords_col: i64,
) -> *mut Optional<GeoPoint> {
    let find = |col, name| if col == COLKEY_NULL { column_key(obj.table(), name) } else { col };
    let (type_col, coords_col) = (find(type_col, TYPE_COL), find(coords_col, COORDS_COL)); // Throws
    // SAFETY: same contract.
    unsafe { Optional::write(ret, read_point(obj, type_col, coords_col)) } // Throws
}

impl Print for GeoPoint {
    fn print(&self, out: &mut OStream) {
        Geospatial::from_point(Some(*self)).print(out); // Throws
    }
}
