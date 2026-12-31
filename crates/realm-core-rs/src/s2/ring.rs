//! `s2loop.cc`: a loop of edges on the sphere. Its inside is on the left of the edges.

use std::cell::RefCell;
use std::collections::hash_map::{Entry, HashMap};
use std::f64::consts::{FRAC_PI_2, PI};

use super::edges::{Candidates, Crosser, EdgeIndex, WedgeRelation, Wedges};
use super::point::{ordered_ccw, turn_angle, Point};
use super::rect::{LatLng, Latitudes, Longitudes, Rect};
use super::log::{log, Level, Source};

/// How a loop A is to a loop B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopRelation {
    Crosses,
    Contains,
    /// B contains A, or they have nothing in common.
    Other,
}

/// `S2Loop`
pub struct Loop {
    points: Vec<Point>,
    bound: Rect,
    /// Whether [`Point::origin`] is inside.
    has_origin: bool,
    index: RefCell<EdgeIndex>,
}

impl Loop {
    /// `S2Loop(vertices)`. There must be at least three points.
    pub fn new(points: Vec<Point>) -> Self {
        assert!(points.len() >= 3);
        let mut this = Loop { points, bound: Rect::FULL, has_origin: false, index: RefCell::new(EdgeIndex::new()) };
        // It is a guess that the origin is outside. It is wrong if the test for a point of the loop has the wrong result.
        // Of the loops that have a point B, the one with the fixed vector `ortho` on its left at B contains it.
        let b = this.point(1);
        if ordered_ccw(b.ortho(), this.point(0), this.point(2), b) != this.contains(b) {
            this.has_origin = true;
        }
        this.set_bound();
        this
    }

    /// `InitBound()`
    fn set_bound(&mut self) {
        let mut bound = Rect::around_edges((0..=self.points.len()).map(|i| self.point(i)));
        // `contains` looks at this.
        self.bound = Rect::FULL;
        if self.contains(Point([0.0, 0.0, 1.0])) {
            bound = Rect { lat: Latitudes { lo: bound.lat.lo, hi: FRAC_PI_2 }, lng: Longitudes::FULL };
        }
        // If the south pole is inside, the loop goes around the sphere or has the north pole too.
        if bound.lng.is_full() && self.contains(Point([0.0, 0.0, -1.0])) {
            bound.lat.lo = -FRAC_PI_2;
        }
        self.bound = bound;
    }

    pub fn bound(&self) -> &Rect {
        &self.bound
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    /// `vertex(i)`: the points twice, one after the other.
    pub fn point(&self, i: usize) -> Point {
        *self.point_ref(i)
    }

    fn point_ref(&self, i: usize) -> &Point {
        &self.points[if i < self.points.len() { i } else { i - self.points.len() }]
    }

    /// `IsValid(err)`: the reason if the loop is not valid.
    pub fn check(&self) -> Result<(), String> {
        let failed = |reason: String| {
            log(Source::Loop, Level::Error, || reason.clone());
            Err(reason)
        };
        let count = self.points.len();
        if let Some(i) = self.points.iter().position(|point| !point.is_unit_length()) {
            return failed(format!("Vertex {i} is not unit length"));
        }
        let mut indexes = HashMap::with_capacity(count);
        for (i, point) in self.points.iter().enumerate() {
            match indexes.entry(point.key()) {
                Entry::Occupied(other) => return failed(format!("Duplicate vertices: {} and {i}", other.get())),
                Entry::Vacant(entry) => entry.insert(i),
            };
        }

        self.index.borrow_mut().expect(&self.points, count);
        for i in 0..count {
            let (a, b) = (self.point_ref(i), self.point_ref(i + 1));
            let mut crosser = Crosser::new(a, b, self.point_ref(0));
            let mut previous = None;
            // Each pair of edges is tested once, and not those with a common point.
            for k in self.candidates(*a, *b).filter(|&k| k > i + 1) {
                if previous != Some(k) {
                    crosser.restart_at(self.point_ref(k));
                }
                previous = Some(k + 1);
                if crosser.crossing(self.point_ref(k + 1)) > 0 {
                    let [a, b, c, d] = [i, i + 1, k, k + 1].map(|i| LatLng::of(self.point(i)));
                    return Err(format!(
                        "Edges {i} and {k} cross. Edge locations in degrees: {a}-{b} and {c}-{d}"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The edges that can cross the edge from `a` to `b`.
    fn candidates(&self, a: Point, b: Point) -> Candidates {
        self.index.borrow_mut().candidates(&self.points, a, b)
    }

    /// `FindVertex(p)`: the index of a point, from 1 to the number of points.
    fn find(&self, point: Point) -> Option<usize> {
        (1..=self.points.len()).find(|&i| self.point(i) == point)
    }

    /// `IsNormalized()`: whether the loop has at most half of the sphere inside.
    pub fn is_normalized(&self) -> bool {
        self.bound.lng.len() < PI || self.turning_angle() >= -1e-14
    }

    /// `Normalize()`: turns the loop around if the other side is smaller.
    pub fn normalize(&mut self) {
        if self.is_normalized() {
            return;
        }
        *self.index.get_mut() = EdgeIndex::new();
        self.points.reverse();
        self.has_origin = !self.has_origin;
        if self.bound.lat.lo > -FRAC_PI_2 && self.bound.lat.hi < FRAC_PI_2 {
            // Now both poles are inside.
            self.bound = Rect::FULL;
        } else {
            self.set_bound();
        }
    }

    /// `GetTurningAngle()`: the sum of the angles at all points. It begins at the smallest point and goes to the smaller one
    /// of its neighbors, so the sum is exactly the same for all loops with these points.
    fn turning_angle(&self) -> f64 {
        let count = self.points.len();
        let first = (1..count).fold(0, |first, i| if self.point(i) < self.point(first) { i } else { first });
        let forward = self.point(first + 1) < self.point(first + count - 1);
        // The point after `step` steps
        let at = |step: usize| self.point((first + if forward { step } else { count - step }) % count);
        let mut angle = turn_angle(at(count - 1), at(0), at(1));
        for step in 1..count {
            angle += turn_angle(at(step - 1), at(step), at((step + 1) % count));
        }
        if forward { angle } else { -angle }
    }

    /// `Contains(point)`
    pub fn contains(&self, point: Point) -> bool {
        if !self.bound.contains(point) {
            return false;
        }
        let origin = Point::origin();
        let mut crosser = Crosser::new(&origin, &point, &self.points[0]);
        let mut inside = self.has_origin;
        // The index does not help much with such a long edge.
        if self.points.len() < 2000 {
            for i in 1..=self.points.len() {
                inside ^= crosser.counts_as_crossing(self.point_ref(i));
            }
            return inside;
        }
        let mut previous = None;
        for i in self.candidates(origin, point) {
            if i == 0 || previous != Some(i - 1) {
                crosser.restart_at(self.point_ref(i));
            }
            previous = Some(i);
            inside ^= crosser.counts_as_crossing(self.point_ref(i + 1));
        }
        inside
    }

    /// `AreBoundariesCrossing(b, wedge_processor)`: whether an edge of this loop crosses one of `other`. For each point that
    /// both loops have it calls `visit`, which ends the search by returning true.
    fn crosses(&self, other: &Self, mut visit: impl FnMut(Wedges) -> bool) -> bool {
        self.index.borrow_mut().expect(&self.points, other.points.len());
        for k in 0..other.points.len() {
            let (a, b) = (other.point_ref(k), other.point_ref(k + 1));
            let mut crosser = Crosser::new(a, b, other.point_ref(0));
            let mut previous = None;
            for i in self.candidates(*a, *b) {
                if i == 0 || previous != Some(i - 1) {
                    crosser.restart_at(self.point_ref(i));
                }
                previous = Some(i);
                let at = self.point(i + 1);
                match crosser.crossing(self.point_ref(i + 1)) {
                    crossing if crossing > 0 => return true,
                    0 if at == *b => {
                        let wedges = Wedges {
                            a0: self.point(i),
                            a2: self.point(i + 2),
                            b0: *a,
                            b2: other.point(k + 2),
                            at,
                        };
                        if visit(wedges) {
                            return false;
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Whether a point of another loop is inside of this loop or one of its points.
    fn has(&self, point: Point) -> bool {
        self.contains(point) || self.find(point).is_some()
    }

    /// `Contains(other)`: whether all that is inside of `other` is inside of this loop.
    pub fn contains_loop(&self, other: &Self) -> bool {
        if !self.bound.contains_all(&other.bound) || !self.has(other.point(0)) {
            return false;
        }
        let mut all_contained = true;
        let crosses = self.crosses(other, |wedges| {
            all_contained = wedges.contains();
            !all_contained
        });
        if crosses || !all_contained {
            return false;
        }
        // Both loops together can be the whole sphere: then each has the edges of the other one inside.
        let point = self.point(0);
        !(self.bound.union(&other.bound).is_full() && other.contains(point) && other.find(point).is_none())
    }

    /// `ContainsOrCrosses(other)`. Together the loops are not the whole sphere.
    pub fn relation(&self, other: &Self) -> LoopRelation {
        if !self.bound.intersects(&other.bound) {
            return LoopRelation::Other;
        }
        let (mut overlaps, mut contains, mut is_contained, mut disjoint) = (false, false, false, false);
        let crosses = self.crosses(other, |wedges| {
            match wedges.relation() {
                WedgeRelation::Overlaps => overlaps = true,
                WedgeRelation::Contains => contains = true,
                WedgeRelation::IsContained => is_contained = true,
                WedgeRelation::Disjoint => disjoint = true,
                WedgeRelation::Equal => {}
            }
            overlaps |= contains && is_contained;
            overlaps
        });
        if crosses || overlaps {
            LoopRelation::Crosses
        } else if !is_contained && !disjoint && self.bound.contains_all(&other.bound) && self.has(other.point(0)) {
            LoopRelation::Contains
        } else {
            LoopRelation::Other
        }
    }

    /// `ContainsNested(other)`: whether this loop contains `other`. The loops do not cross.
    pub fn contains_nested(&self, other: &Self) -> bool {
        if !self.bound.contains_all(&other.bound) {
            return false;
        }
        let at = other.point(1);
        match self.find(at) {
            None => self.contains(at),
            Some(i) => {
                let (a0, a2) = (self.point(i - 1), self.point(i + 1));
                Wedges { a0, a2, b0: other.point(0), b2: other.point(2), at }.contains()
            }
        }
    }
}
