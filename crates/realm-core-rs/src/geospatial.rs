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

use core::cell::OnceCell;
use core::ffi::CStr;

use s2::{PolygonBox, Region, S2Loop, S2Point, S2Polygon};

use crate::collection_parent::elem::F64;
use crate::cxx::with_string;
use crate::error_codes::code;
use crate::libstdcxx::{LocalVec, StdString, StdVec};
use crate::lst::Lst;
use crate::obj::Obj;
use crate::status::Status;
use crate::printable::Print;
use crate::to_string::{format, OStream};
use crate::types::Printable;

// ---------------------------------------------------------------------------
// The shapes
// ---------------------------------------------------------------------------

/// `GeoPoint`, in degrees. The altitude is NaN if there is none.
#[derive(Clone, Copy)]
pub struct GeoPoint {
    pub(crate) longitude: f64,
    pub(crate) latitude: f64,
    pub(crate) altitude: f64,
}

/// `GeoBox`
#[derive(Clone, Copy)]
pub struct GeoBox {
    lo: GeoPoint,
    hi: GeoPoint,
}

/// `GeoCircle`
#[derive(Clone, Copy)]
pub struct GeoCircle {
    radius_radians: f64,
    center: GeoPoint,
}

/// `GeoPolygon`: its rings.
#[derive(Clone)]
pub struct GeoPolygon(Vec<Vec<GeoPoint>>);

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

    /// The coordinates, like `[1, 2]`.
    fn to_text(&self) -> Vec<u8> {
        let coordinates = [self.longitude, self.latitude, self.altitude].map(Printable::double);
        if self.altitude.is_nan() {
            format(c"[%1, %2]", &coordinates[..2])
        } else {
            format(c"[%1, %2, %3]", &coordinates)
        }
    }

    /// `Printable(const GeoPoint&)`: prints `Geospatial(point)`.
    fn printable(&self) -> Printable<'_> {
        Printable::Value(self)
    }
}

impl GeoPolygon {
    /// `polygon_str`
    fn to_text(&self) -> Vec<u8> {
        let ring_text = |ring: &Vec<GeoPoint>| {
            let points: Vec<_> = ring.iter().map(GeoPoint::to_text).collect();
            [b"{", &*points.join(&b", "[..]), b"}"].concat()
        };
        let rings: Vec<_> = self.0.iter().map(ring_text).collect();
        [b"GeoPolygon(", &*rings.join(&b", "[..]), b")"].concat()
    }
}

impl GeoBox {
    /// `to_polygon()`
    fn to_polygon(self) -> GeoPolygon {
        let GeoBox { lo, hi } = self;
        let (top_left, bottom_right) =
            (GeoPoint::flat(lo.longitude, hi.latitude), GeoPoint::flat(hi.longitude, lo.latitude));
        GeoPolygon(vec![vec![lo, top_left, hi, bottom_right, lo]])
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

/// The value of a [`Geospatial`].
#[derive(Clone)]
enum Shape {
    Point(GeoPoint),
    Box(GeoBox),
    Polygon(GeoPolygon),
    Circle(GeoCircle),
}

/// `Geospatial`: a shape, and the region for it once that is needed.
pub struct Geospatial {
    shape: Shape,
    region: OnceCell<GeoRegion>,
}

impl Geospatial {
    fn new(shape: Shape) -> Self {
        Geospatial { shape, region: OnceCell::new() }
    }

    pub(crate) fn of_box(lo: GeoPoint, hi: GeoPoint) -> Self {
        Self::new(Shape::Box(GeoBox { lo, hi }))
    }

    pub(crate) fn of_circle(center: GeoPoint, radius_radians: f64) -> Self {
        Self::new(Shape::Circle(GeoCircle { radius_radians, center }))
    }

    pub(crate) fn of_polygon(rings: Vec<Vec<GeoPoint>>) -> Self {
        Self::new(Shape::Polygon(GeoPolygon(rings)))
    }

    /// `to_string()`
    fn to_text(&self) -> Vec<u8> {
        // Throws
        match &self.shape {
            Shape::Point(point) => [b"GeoPoint(", &*point.to_text(), b")"].concat(),
            Shape::Box(r#box) => r#box.to_polygon().to_text(),
            Shape::Polygon(polygon) => polygon.to_text(),
            Shape::Circle(circle) => {
                let center = circle.center.to_text();
                format(c"GeoCircle(%1, %2)", &[Printable::bytes(&center), Printable::double(circle.radius_radians)])
            }
        }
    }

    /// `is_valid()`: the reason if there is no region for this value.
    pub(crate) fn status(&self) -> Status {
        match self.shape {
            Shape::Box(_) | Shape::Polygon(_) | Shape::Circle(_) => {
                self.region.get_or_init(|| GeoRegion::new(self)).status.clone() // Throws
            }
            Shape::Point(_) => Status::OK,
        }
    }
}

impl Clone for Geospatial {
    /// The shape, without the region.
    fn clone(&self) -> Self {
        Self::new(self.shape.clone())
    }
}

// ---------------------------------------------------------------------------
// GeoRegion
// ---------------------------------------------------------------------------

/// `GeoRegion`: the S2 region for a shape, or the reason why there is none.
pub struct GeoRegion {
    region: Option<Region>,
    status: Status,
}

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
    loops.reserve(polygon.0.len()); // Throws
    with_string(b"", |err| {
        let mut loops = Loops(&mut loops.0);
        for (ndx, ring) in polygon.0.iter().enumerate() {
            parse_ring(ndx, ring, &mut loops, err)?; // Throws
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
    pub(crate) fn new(geo: &Geospatial) -> Self {
        let failed = |status| GeoRegion { region: None, status };
        // Throws
        match &geo.shape {
            Shape::Point(_) => failed(invalid(b"A point cannot be used on the right hand side of GEOWITHIN query")),
            Shape::Box(r#box) => Self::from_polygon(&r#box.to_polygon()),
            Shape::Polygon(polygon) => Self::from_polygon(polygon),
            &Shape::Circle(GeoCircle { radius_radians, center }) => match coord_to_point(&center) {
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

    /// `get_conversion_status()`
    pub(crate) fn status(&self) -> &Status {
        &self.status
    }

    /// `contains(point)`
    pub(crate) fn contains(&self, point: Option<GeoPoint>) -> bool {
        let (Some(point), Some(region), true) = (point, &self.region, self.status.is_ok()) else { return false };
        let place = s2::LatLng::from_degrees(point.latitude, point.longitude);
        place.is_valid() && region.contains(&place.to_point())
    }
}

// ---------------------------------------------------------------------------
// Links to embedded objects with a point
// ---------------------------------------------------------------------------

/// `type_is_valid(str)`: whether the type of an object is `Point`, in any case.
fn is_point(obj: &Obj, type_col: i64) -> bool {
    obj.value(type_col).bytes().is_some_and(|r#type| r#type.eq_ignore_ascii_case(b"point"))
}

/// The point in an object, or `None` if it does not have at least two coordinates.
///
/// The columns must be one of strings and one of lists of doubles in the table of the object.
pub(crate) fn read_point(obj: &Obj, type_col: i64, coords_col: i64) -> Option<GeoPoint> {
    if !is_point(obj, type_col) {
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
// Printing
// ---------------------------------------------------------------------------

impl Print for Geospatial {
    fn print(&self, out: &mut OStream) {
        out.write(&self.to_text()); // Throws
    }
}

impl Print for GeoPoint {
    fn print(&self, out: &mut OStream) {
        Geospatial::new(Shape::Point(*self)).print(out); // Throws
    }
}
