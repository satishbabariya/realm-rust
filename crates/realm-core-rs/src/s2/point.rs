//! `s2.cc`: points on the sphere, and on which side of a line a point is.

use core::ops::{Add, Div, Mul, Neg, Sub};

/// `S2Point`: a vector, mostly of length 1. The order is that of the coordinates.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Point(pub [f64; 3]);

impl Add for Point {
    type Output = Self;
    fn add(self, Point([x, y, z]): Self) -> Self {
        Point([self.0[0] + x, self.0[1] + y, self.0[2] + z])
    }
}

impl Sub for Point {
    type Output = Self;
    fn sub(self, Point([x, y, z]): Self) -> Self {
        Point([self.0[0] - x, self.0[1] - y, self.0[2] - z])
    }
}

impl Mul<f64> for Point {
    type Output = Self;
    fn mul(self, factor: f64) -> Self {
        Point(self.0.map(|coordinate| coordinate * factor))
    }
}

impl Div<f64> for Point {
    type Output = Self;
    fn div(self, divisor: f64) -> Self {
        Point(self.0.map(|coordinate| coordinate / divisor))
    }
}

impl Neg for Point {
    type Output = Self;
    fn neg(self) -> Self {
        Point(self.0.map(|coordinate| -coordinate))
    }
}

impl Point {
    /// `S2::Origin()`: a point that is not likely to be on a line that a user gives. Whether something is inside of a
    /// loop is counted from here.
    pub fn origin() -> Self {
        Point([0.00457, 1.0, 0.0321]).normalize()
    }

    pub fn dot(self, Point(b): Self) -> f64 {
        let a = self.0;
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }

    pub fn cross(self, Point(b): Self) -> Self {
        let a = self.0;
        Point([a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]])
    }

    /// The square of the length.
    pub fn norm2(self) -> f64 {
        self.dot(self)
    }

    pub fn norm(self) -> f64 {
        self.norm2().sqrt()
    }

    /// The vector of length 1 in this direction.
    pub fn normalize(self) -> Self {
        let norm = self.norm();
        self * if norm != 0.0 { 1.0 / norm } else { norm }
    }

    /// The angle between the vectors, in radians.
    pub fn angle(self, other: Self) -> f64 {
        self.cross(other).norm().atan2(self.dot(other))
    }

    pub fn is_unit_length(self) -> bool {
        (self.norm2() - 1.0).abs() <= 1e-15
    }

    /// The index of the coordinate with the largest absolute value.
    pub fn largest_component(self) -> usize {
        let [x, y, z] = self.0.map(f64::abs);
        if x > y {
            if x > z { 0 } else { 2 }
        } else if y > z {
            1
        } else {
            2
        }
    }

    /// `S2::Ortho(a)`: a vector of length 1 that is orthogonal to this one.
    pub fn ortho(self) -> Self {
        let mut other = [0.012, 0.0053, 0.00457];
        other[(self.largest_component() + 2) % 3] = 1.0;
        self.cross(Point(other)).normalize()
    }

    /// `S2::RobustCrossProd(a, b)`: a vector in the direction of the cross product, also if the points are very near to
    /// each other. If they are the same, it is any orthogonal vector.
    pub fn robust_cross(self, other: Self) -> Self {
        let product = (other + self).cross(other - self);
        if product != Point([0.0; 3]) { product } else { self.ortho() }
    }

    /// These coordinates as a key: 0 and -0 are the same.
    pub fn key(self) -> [u64; 3] {
        self.0.map(|coordinate| (coordinate + 0.0).to_bits())
    }
}

/// `S2::RobustCCW(a, b, c)`: 1 if the points are counterclockwise, -1 if they are clockwise, and 0 if two of them are the
/// same.
pub fn ccw(a: Point, b: Point, c: Point) -> i32 {
    ccw_with(a, b, c, a.cross(b))
}

/// [`ccw`] when the cross product of the first two points is known.
#[inline]
pub fn ccw_with(a: Point, b: Point, c: Point, a_cross_b: Point) -> i32 {
    /// 14 * 2^-54
    const MAX_ERROR: f64 = 0.8e-15;
    let determinant = a_cross_b.dot(c);
    if determinant > MAX_ERROR {
        1
    } else if determinant < -MAX_ERROR {
        -1
    } else {
        expensive_ccw(a, b, c)
    }
}

/// The sign of a number, where that of a NaN is 0.
fn sign(number: f64) -> i32 {
    i32::from(number > 0.0) - i32::from(number < 0.0)
}

/// The sign with which `b` is nearer to `a`.
fn difference_sign(dot: f64) -> f64 {
    if dot > 0.0 { -1.0 } else { 1.0 }
}

/// `S2::ExpensiveCCW(a, b, c)`: [`ccw`] of points that are nearly on one line. It takes the differences between the points,
/// and the corner that is opposite to the longest edge as the origin.
fn expensive_ccw(a: Point, b: Point, c: Point) -> i32 {
    if a == b || b == c || c == a {
        return 0;
    }
    let sab = difference_sign(a.dot(b));
    let sbc = difference_sign(b.dot(c));
    let sca = difference_sign(c.dot(a));
    let (vab, vbc, vca) = (a + b * sab, b + c * sbc, c + a * sca);
    let (dab, dbc, dca) = (vab.norm2(), vbc.norm2(), vca.norm2());

    let from_c = || vca.cross(vbc).dot(c) * sca;
    let determinant = if dca < dbc || (dca == dbc && a < b) {
        if dab < dbc || (dab == dbc && a < c) { vab.cross(vca).dot(a) * sab } else { from_c() }
    } else if dab < dca || (dab == dca && b < c) {
        vbc.cross(vab).dot(b) * sbc
    } else {
        from_c()
    };
    if sign(determinant) != 0 {
        return sign(determinant);
    }

    // The points are on one line as far as numbers can tell. They are moved by a tiny vector (e, e^2, e^3): that is the
    // same as the order around the origin in the plane of Y and Z, then of Z and X, then of X and Y.
    let in_plane = |i: usize, k: usize| {
        let [a, b, c] = [a, b, c].map(|point| [point.0[i], point.0[k]]);
        planar_ordered_ccw(a, b, c)
    };
    [(1, 2), (2, 0), (0, 1)].into_iter().map(|(i, k)| in_plane(i, k)).find(|&ccw| ccw != 0).unwrap_or(0)
}

/// `PlanarCCW(a, b)`: 1 if the edge goes counterclockwise around the origin.
fn planar_ccw(a: [f64; 2], b: [f64; 2]) -> i32 {
    let dot = |a: [f64; 2], b: [f64; 2]| a[0] * b[0] + a[1] * b[1];
    let cross = |a: [f64; 2], b: [f64; 2]| a[0] * b[1] - a[1] * b[0];
    let sab = difference_sign(dot(a, b));
    let vab = [a[0] + sab * b[0], a[1] + sab * b[1]];
    let (da, db) = (dot(a, a), dot(b, b));
    sign(if da < db || (da == db && a < b) { cross(a, vab) * sab } else { cross(vab, b) })
}

/// `PlanarOrderedCCW(a, b, c)`
fn planar_ordered_ccw(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> i32 {
    (planar_ccw(a, b) + planar_ccw(b, c) + planar_ccw(c, a)).signum()
}

/// `S2::OrderedCCW(a, b, c, o)`: whether the edges OA, OB and OC are in this order counterclockwise around O.
pub fn ordered_ccw(a: Point, b: Point, c: Point, o: Point) -> bool {
    let sum = i32::from(ccw(b, o, a) >= 0) + i32::from(ccw(c, o, b) >= 0) + i32::from(ccw(a, o, c) > 0);
    sum >= 2
}

/// `S2::TurnAngle(a, b, c)`: the angle by which the way from A over B to C turns at B. It is positive to the left.
pub fn turn_angle(a: Point, b: Point, c: Point) -> f64 {
    let angle = b.robust_cross(a).angle(c.robust_cross(b));
    if ccw(a, b, c) > 0 { angle } else { -angle }
}
