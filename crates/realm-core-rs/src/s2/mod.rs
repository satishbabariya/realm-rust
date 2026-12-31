//! The part of Google's S2 library that queries for places need: polygons and circles on a sphere.
//!
//! This does the same calculations in the same order as the C++ library (`src/external/s2`), because the last bits of the
//! numbers decide on which side of an edge a point is that is nearly on it. The names of its functions are in the comments.
#![forbid(unsafe_code)]

mod cell;
mod edges;
mod log;
mod point;
mod polygon;
mod rect;
mod ring;

#[cfg(not(test))]
pub(crate) use self::log::release_loggers;
pub use self::point::Point;
pub use self::polygon::Polygon;
pub use self::rect::LatLng;
pub use self::ring::Loop;


/// `S2Cap`: a circle on the sphere, with its inside.
pub struct Cap {
    axis: Point,
    /// How far the top of the circle is above the plane through its edge: 0 for a point, and 2 for the whole sphere.
    height: f64,
}

impl Cap {
    /// `FromAxisAngle(axis, angle)`: the circle around a point, with the radius in radians.
    pub fn new(axis: Point, radius: f64) -> Self {
        let half = (0.5 * radius).sin();
        Cap { axis, height: if radius >= std::f64::consts::PI { 2.0 } else { 2.0 * half * half } }
    }

    pub fn contains(&self, point: Point) -> bool {
        (self.axis - point).norm2() <= 2.0 * self.height
    }
}
