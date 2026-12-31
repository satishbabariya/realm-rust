//! `s2latlng.cc`, `s2latlngrect.cc`, `r1interval.h` and `s1interval.cc`: latitudes and longitudes.

use core::f64::consts::{FRAC_PI_2, PI};
use core::fmt;

use super::point::Point;

/// `std::min`: the first number if they are equal, or if one is not a number.
fn min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

/// `std::max`: like [`min`].
fn max(a: f64, b: f64) -> f64 {
    if a < b { b } else { a }
}

/// `remainder(x, 2 * M_PI)`: the difference to the nearest multiple of 2π. As in IEEE 754 the result is exact.
fn remainder_of_turn(x: f64) -> f64 {
    const TURN: f64 = 2.0 * PI;
    // The remainder of two turns also says whether the number of turns is odd: half a turn goes to an even number.
    let mut rest = x.abs() % (2.0 * TURN);
    if rest + rest > TURN {
        rest -= TURN;
        if rest + rest >= TURN {
            rest -= TURN;
        }
    }
    if x.is_sign_negative() { -rest } else { rest }
}

/// `S2LatLng`: a latitude and a longitude, in radians.
#[derive(Clone, Copy, Debug)]
pub struct LatLng {
    pub lat: f64,
    pub lng: f64,
}

impl LatLng {
    pub fn from_degrees(lat: f64, lng: f64) -> Self {
        LatLng { lat: (PI / 180.0) * lat, lng: (PI / 180.0) * lng }
    }

    /// `S2LatLng(point)`
    pub fn of(Point([x, y, z]): Point) -> Self {
        LatLng { lat: z.atan2((x * x + y * y).sqrt()), lng: y.atan2(x) }
    }

    pub fn is_valid(&self) -> bool {
        self.lat.abs() <= FRAC_PI_2 && self.lng.abs() <= PI
    }

    /// The latitude is moved to the pole if it is beyond, and the longitude to the range from -π to π.
    pub fn normalized(&self) -> Self {
        LatLng { lat: max(-FRAC_PI_2, min(FRAC_PI_2, self.lat)), lng: remainder_of_turn(self.lng) }
    }

    pub fn to_point(self) -> Point {
        let cos_lat = self.lat.cos();
        Point([self.lng.cos() * cos_lat, self.lng.sin() * cos_lat, self.lat.sin()])
    }
}

impl fmt::Display for LatLng {
    /// The numbers in degrees, with 7 digits after the point.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{:.7}, {:.7}]", self.lat * (180.0 / PI), self.lng * (180.0 / PI))
    }
}

/// `R1Interval`: a range of latitudes. It is empty if `lo` is more than `hi`.
#[derive(Clone, Copy, Debug)]
pub struct Latitudes {
    pub lo: f64,
    pub hi: f64,
}

impl Latitudes {
    const FULL: Self = Latitudes { lo: -FRAC_PI_2, hi: FRAC_PI_2 };

    fn is_empty(&self) -> bool {
        self.lo > self.hi
    }

    fn contains(&self, lat: f64) -> bool {
        lat >= self.lo && lat <= self.hi
    }

    fn contains_all(&self, other: &Self) -> bool {
        other.is_empty() || (other.lo >= self.lo && other.hi <= self.hi)
    }

    fn intersects(&self, other: &Self) -> bool {
        if self.lo <= other.lo {
            other.lo <= self.hi && other.lo <= other.hi
        } else {
            self.lo <= other.hi && self.lo <= self.hi
        }
    }

    fn union(&self, other: &Self) -> Self {
        if self.is_empty() {
            *other
        } else if other.is_empty() {
            *self
        } else {
            Latitudes { lo: min(self.lo, other.lo), hi: max(self.hi, other.hi) }
        }
    }
}

/// `S1Interval`: a range of longitudes. If `lo` is more than `hi`, it goes over the line at 180 degrees.
#[derive(Clone, Copy, Debug)]
pub struct Longitudes {
    pub lo: f64,
    pub hi: f64,
}

/// `PositiveDistance(a, b)`: the way from `a` to `b` in the positive direction, from 0 to 2π.
fn positive_distance(a: f64, b: f64) -> f64 {
    let distance = b - a;
    if distance >= 0.0 { distance } else { (b + PI) - (a - PI) }
}

/// The line at 180 degrees is π, except in the full range.
fn canonical(lng: f64) -> f64 {
    if lng == -PI { PI } else { lng }
}

impl Longitudes {
    const EMPTY: Self = Longitudes { lo: PI, hi: -PI };
    pub const FULL: Self = Longitudes { lo: -PI, hi: PI };

    pub fn is_full(&self) -> bool {
        self.hi - self.lo == 2.0 * PI
    }

    fn is_empty(&self) -> bool {
        self.lo - self.hi == 2.0 * PI
    }

    fn is_inverted(&self) -> bool {
        self.lo > self.hi
    }

    /// The length, which is less than 0 for an empty range.
    pub fn len(&self) -> f64 {
        let len = self.hi - self.lo;
        if len >= 0.0 {
            return len;
        }
        let len = len + 2.0 * PI;
        if len > 0.0 { len } else { -1.0 }
    }

    /// The shorter range between two longitudes.
    fn between(a: f64, b: f64) -> Self {
        let (a, b) = (canonical(a), canonical(b));
        if positive_distance(a, b) <= PI { Longitudes { lo: a, hi: b } } else { Longitudes { lo: b, hi: a } }
    }

    fn contains(&self, lng: f64) -> bool {
        self.fast_contains(canonical(lng))
    }

    /// [`Self::contains`] for a longitude that is not -π.
    fn fast_contains(&self, lng: f64) -> bool {
        if self.is_inverted() {
            (lng >= self.lo || lng <= self.hi) && !self.is_empty()
        } else {
            lng >= self.lo && lng <= self.hi
        }
    }

    fn contains_all(&self, other: &Self) -> bool {
        match (self.is_inverted(), other.is_inverted()) {
            (true, false) => (other.lo >= self.lo || other.hi <= self.hi) && !self.is_empty(),
            (false, true) => self.is_full() || other.is_empty(),
            _ => other.lo >= self.lo && other.hi <= self.hi,
        }
    }

    fn intersects(&self, other: &Self) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        match (self.is_inverted(), other.is_inverted()) {
            (true, true) => true,
            (false, false) => other.lo <= self.hi && other.hi >= self.lo,
            _ => other.lo <= self.hi || other.hi >= self.lo,
        }
    }

    fn union(&self, other: &Self) -> Self {
        if other.is_empty() {
            return *self;
        }
        let from_other = Longitudes { lo: other.lo, hi: self.hi };
        let to_other = Longitudes { lo: self.lo, hi: other.hi };
        match (self.fast_contains(other.lo), self.fast_contains(other.hi)) {
            (true, true) if self.contains_all(other) => *self,
            (true, true) => Self::FULL,
            (true, false) => to_other,
            (false, true) => from_other,
            (false, false) if self.is_empty() || other.fast_contains(self.lo) => *other,
            // The ranges have nothing in common: the smaller gap is filled.
            (false, false) => {
                let before = positive_distance(other.hi, self.lo);
                let after = positive_distance(self.hi, other.lo);
                if before < after { from_other } else { to_other }
            }
        }
    }
}

/// `S2LatLngRect`: a range of latitudes and one of longitudes.
#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub lat: Latitudes,
    pub lng: Longitudes,
}

impl Rect {
    pub const EMPTY: Self = Rect { lat: Latitudes { lo: 1.0, hi: 0.0 }, lng: Longitudes::EMPTY };
    pub const FULL: Self = Rect { lat: Latitudes::FULL, lng: Longitudes::FULL };

    pub fn is_full(&self) -> bool {
        self.lat.lo == -FRAC_PI_2 && self.lat.hi == FRAC_PI_2 && self.lng.is_full()
    }

    pub fn contains(&self, point: Point) -> bool {
        let LatLng { lat, lng } = LatLng::of(point);
        self.lat.contains(lat) && self.lng.contains(lng)
    }

    pub fn contains_all(&self, other: &Self) -> bool {
        self.lat.contains_all(&other.lat) && self.lng.contains_all(&other.lng)
    }

    pub fn intersects(&self, other: &Self) -> bool {
        self.lat.intersects(&other.lat) && self.lng.intersects(&other.lng)
    }

    pub fn union(&self, other: &Self) -> Self {
        Rect { lat: self.lat.union(&other.lat), lng: self.lng.union(&other.lng) }
    }

    /// `S2EdgeUtil::RectBounder`: the rectangle around the edges between these points. It can be larger than the one around
    /// the points, for example if an edge goes over a pole.
    pub fn around_edges(points: impl Iterator<Item = Point>) -> Self {
        let mut bound = Self::EMPTY;
        let mut previous: Option<(Point, LatLng)> = None;
        for b in points {
            let b_place = LatLng::of(b);
            match previous {
                None => {
                    bound.lat = Latitudes { lo: b_place.lat, hi: b_place.lat };
                    let lng = canonical(b_place.lng);
                    bound.lng = Longitudes { lo: lng, hi: lng };
                }
                Some((a, a_place)) => bound.add_edge(a, a_place, b, b_place),
            }
            previous = Some((b, b_place));
        }
        bound
    }

    fn add_edge(&mut self, a: Point, a_place: LatLng, b: Point, b_place: LatLng) {
        let lat = Latitudes { lo: min(a_place.lat, b_place.lat), hi: max(a_place.lat, b_place.lat) };
        *self = self.union(&Rect { lat, lng: Longitudes::between(a_place.lng, b_place.lng) });

        // The largest or smallest latitude can be inside of the edge. This is so if its ends are on different sides of the
        // vector `direction`, which is orthogonal to the edge and goes through the equator.
        let a_cross_b = a.robust_cross(b);
        let direction = a_cross_b.cross(Point([0.0, 0.0, 1.0]));
        let (da, db) = (direction.dot(a), direction.dot(b));
        if da * db < 0.0 {
            let lat = (a_cross_b.0[2] / a_cross_b.norm()).abs().acos();
            if da < 0.0 {
                self.lat.hi = max(lat, self.lat.hi);
            } else {
                self.lat.lo = min(-lat, self.lat.lo);
            }
            // So near to a pole it is not certain on which side of it the edge is.
            if lat >= FRAC_PI_2 - 1e-15 {
                self.lng = Longitudes::FULL;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remainder() {
        assert_eq!(remainder_of_turn(1.0), 1.0);
        assert_eq!(remainder_of_turn(PI), PI);
        assert_eq!(remainder_of_turn(-PI), -PI);
        assert_eq!(remainder_of_turn(3.0 * PI), 3.0 * PI - 4.0 * PI);
        assert!(remainder_of_turn(-0.0).is_sign_negative());
    }

    #[test]
    fn text() {
        // The number is exactly between two texts: the last digit is even.
        assert_eq!(format!("{:.7}", 0.00390625), "0.0039062");
        assert_eq!(LatLng::from_degrees(-179.5, 0.25).to_string(), "[-179.5000000, 0.2500000]");
    }

    #[test]
    fn longitudes_over_the_date_line() {
        let range = Longitudes::between(3.0, -3.0);
        assert!(range.is_inverted() && range.contains(PI) && range.contains(-PI) && !range.contains(0.0));
        assert!(range.union(&Longitudes::between(-3.1, 3.05)).contains(-3.05));
    }
}
