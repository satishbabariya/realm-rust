//! `s2edgeutil.cc` and `s2edgeindex.cc`: whether edges cross, and which edges of a loop can cross another one.

use std::ops::Range;

use super::cell::{Cell, CellId, MAX_LEVEL};
use super::point::{ccw_with, ordered_ccw, Point};
use super::log::{log, Level, Source};

/// `S2EdgeUtil::EdgeCrosser`: whether the edges of a chain cross the edge AB.
pub struct Crosser<'a> {
    a: &'a Point,
    b: &'a Point,
    a_cross_b: Point,
    /// The last point of the chain.
    c: &'a Point,
    /// The orientation of the triangle ACB.
    acb: i32,
}

impl<'a> Crosser<'a> {
    pub fn new(a: &'a Point, b: &'a Point, c: &'a Point) -> Self {
        let mut crosser = Crosser { a, b, a_cross_b: a.cross(*b), c, acb: 0 };
        crosser.restart_at(c);
        crosser
    }

    /// Begins a new chain.
    pub fn restart_at(&mut self, c: &'a Point) {
        self.c = c;
        self.acb = -ccw_with(*self.a, *self.b, *c, self.a_cross_b);
    }

    /// `RobustCrossing(d)`: 1 if the edge from the last point to this one crosses AB, -1 if not, and 0 if two of the points
    /// are the same.
    pub fn crossing(&mut self, d: &'a Point) -> i32 {
        let bda = ccw_with(*self.a, *self.b, *d, self.a_cross_b);
        let result = if bda == -self.acb && bda != 0 {
            -1
        } else if bda & self.acb == 0 {
            0
        } else {
            self.same_sides(d)
        };
        self.c = d;
        self.acb = -bda;
        result
    }

    /// `RobustCrossingInternal(d)`: C and D are on different sides of AB. This checks A and B with CD.
    fn same_sides(&self, d: &Point) -> i32 {
        let c_cross_d = self.c.cross(*d);
        let cbd = -ccw_with(*self.c, *d, *self.b, c_cross_d);
        if cbd == self.acb && ccw_with(*self.c, *d, *self.a, c_cross_d) == self.acb {
            1
        } else {
            -1
        }
    }

    /// `EdgeOrVertexCrossing(d)`: whether the edge to this point counts as a crossing. If edges have a point in common, so
    /// many of them count that it is right for a test whether a point is inside of a loop.
    pub fn counts_as_crossing(&mut self, d: &'a Point) -> bool {
        let c = self.c;
        match self.crossing(d) {
            0 => vertex_crossing(*self.a, *self.b, *c, *d),
            crossing => crossing > 0,
        }
    }
}

/// `S2EdgeUtil::VertexCrossing(a, b, c, d)`: whether edges with a common point count as crossing.
fn vertex_crossing(a: Point, b: Point, c: Point, d: Point) -> bool {
    if a == b || c == d {
        false
    } else if a == d {
        ordered_ccw(a.ortho(), c, b, a)
    } else if b == c {
        ordered_ccw(b.ortho(), d, a, b)
    } else if a == c {
        ordered_ccw(a.ortho(), d, b, a)
    } else if b == d {
        ordered_ccw(b.ortho(), c, a, b)
    } else {
        // This happens for points that are very near to each other.
        log(Source::EdgeUtil, Level::Warn, || "VertexCrossing called with 4 distinct vertices".into());
        false
    }
}

/// Two edges of loop A and two of loop B that meet in a point: `[a0, a2, b0, b2]`, where the loops go from `a0` and `b0` over
/// the point to `a2` and `b2`.
#[derive(Clone, Copy)]
pub struct Wedges {
    pub a0: Point,
    pub a2: Point,
    pub b0: Point,
    pub b2: Point,
    pub at: Point,
}

/// `S2EdgeUtil::WedgeRelation`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WedgeRelation {
    Equal,
    Contains,
    IsContained,
    Overlaps,
    Disjoint,
}

impl Wedges {
    /// `WedgeContains`: whether the inside of A near the point has all that of B.
    pub fn contains(self) -> bool {
        let Wedges { a0, a2, b0, b2, at } = self;
        ordered_ccw(a2, b2, b0, at) && ordered_ccw(b0, a0, a2, at)
    }

    /// `GetWedgeRelation`
    pub fn relation(self) -> WedgeRelation {
        let Wedges { a0, a2, b0, b2, at } = self;
        if a0 == b0 && a2 == b2 {
            WedgeRelation::Equal
        } else if ordered_ccw(a0, a2, b2, at) {
            if ordered_ccw(b2, b0, a0, at) {
                WedgeRelation::Contains
            } else if a2 == b2 {
                WedgeRelation::IsContained
            } else {
                WedgeRelation::Overlaps
            }
        } else if ordered_ccw(a0, b0, b2, at) {
            WedgeRelation::IsContained
        } else if ordered_ccw(a0, b0, a2, at) {
            WedgeRelation::Disjoint
        } else {
            WedgeRelation::Overlaps
        }
    }
}

/// The indexes of edges that can cross an edge, in order.
pub enum Candidates {
    All(Range<usize>),
    Some(std::vec::IntoIter<usize>),
}

impl Iterator for Candidates {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        match self {
            Candidates::All(range) => range.next(),
            Candidates::Some(indexes) => indexes.next(),
        }
    }
}

/// `S2EdgeIndex`: finds the edges of a loop that can cross another edge. It makes a table of the cells that have edges only
/// after enough questions.
pub struct EdgeIndex {
    /// The cells that cover each edge, with the index of the edge. This is in the order of the cells.
    cells: Option<Vec<(CellId, usize)>>,
    /// No cell in the table is larger than one of this level.
    smallest_level: i32,
    questions: usize,
}

/// The edges of a loop: edge `i` goes from point `i` to the next one.
fn edge(loop_points: &[Point], index: usize) -> (Point, Point) {
    (loop_points[index], loop_points[if index + 1 < loop_points.len() { index + 1 } else { 0 }])
}

impl EdgeIndex {
    pub fn new() -> Self {
        EdgeIndex { cells: None, smallest_level: MAX_LEVEL, questions: 0 }
    }

    /// `PredictAdditionalCalls(n)`: makes the table if it is worth it for this number of questions.
    pub fn expect(&mut self, loop_points: &[Point], questions: usize) {
        if self.cells.is_some() || loop_points.len() <= 100 || self.questions + questions <= 30 {
            return;
        }
        let mut cells = Vec::with_capacity(loop_points.len());
        for index in 0..loop_points.len() {
            let (a, b) = edge(loop_points, index);
            let (level, cover) = covering(a, b, true);
            self.smallest_level = self.smallest_level.min(level);
            cells.extend(cover.into_iter().map(|cell| (cell, index)));
        }
        cells.sort_unstable();
        self.cells = Some(cells);
    }

    /// `Iterator::GetCandidates(a, b)`
    pub fn candidates(&mut self, loop_points: &[Point], a: Point, b: Point) -> Candidates {
        self.expect(loop_points, 1);
        let Some(cells) = &self.cells else {
            self.questions += 1;
            return Candidates::All(0..loop_points.len());
        };
        let (_, cover) = covering(a, b, false);
        let mut found = Vec::new();
        find_in_parents(cells, self.smallest_level, &cover, &mut found);
        find_in_children(cells, a, b, cover, &mut found);
        found.sort_unstable();
        found.dedup();
        Candidates::Some(found.into_iter())
    }
}

/// The part of the table with the cells from `first` to `last`.
fn cells_between(cells: &[(CellId, usize)], first: CellId, last: CellId) -> &[(CellId, usize)] {
    let start = cells.partition_point(|&(cell, _)| cell < first);
    let len = cells[start..].partition_point(|&(cell, _)| cell <= last);
    &cells[start..start + len]
}

/// `GetEdgesInParentCells`: finds the edges in all cells that a cell of `cover` is in.
fn find_in_parents(cells: &[(CellId, usize)], smallest_level: i32, cover: &[CellId], found: &mut Vec<usize>) {
    let mut parents = Vec::new();
    for cell in cover {
        for level in (smallest_level..cell.level()).rev() {
            let parent = cell.parent(level);
            if parents.contains(&parent) {
                break; // so its parents are in the list too
            }
            parents.push(parent);
        }
    }
    for parent in parents {
        found.extend(cells_between(cells, parent, parent).iter().map(|&(_, index)| index));
    }
}

/// `GetEdgesInChildrenCells`: finds the edges in the cells of `cover` and in all cells in them. If there are many, it leaves
/// out the cells that the edge does not go through.
fn find_in_children(
    cells: &[(CellId, usize)], a: Point, b: Point, mut cover: Vec<CellId>, found: &mut Vec<usize>,
) {
    let mut traversed = 0;
    while let Some(cell) = cover.pop() {
        traversed += 1;
        let (first, last) = cell.range();
        let mut inside = cells_between(cells, first, last);
        if inside.len() >= 16 && !cell.is_leaf() {
            let here = cells_between(inside, cell, cell);
            if here.len() < inside.len() {
                let children = Cell::new(cell).children();
                cover.extend(children.iter().filter(|child| crosses_cell(a, b, child)).map(|child| child.id));
            }
            inside = here;
        }
        found.extend(inside.iter().map(|&(_, index)| index));
    }
    log(Source::EdgeIndex, Level::Trace, || format!("Num cells traversed: {traversed}"));
}

/// `EdgeIntersectsCellBoundary(a, b, cell)`
fn crosses_cell(a: Point, b: Point, cell: &Cell) -> bool {
    let corners = cell.corners();
    (0..4).any(|i| lenient_crossing(a, b, corners[i], corners[(i + 1) % 4]))
}

/// `LenientCrossing(a, b, c, d)`: whether two edges cross. If that is not certain, they do.
fn lenient_crossing(a: Point, b: Point, c: Point, d: Point) -> bool {
    let is_uncertain = |determinant: f64| determinant.abs() < 1e-14;
    let acb = a.cross(c).dot(b);
    let bda = b.cross(d).dot(a);
    if is_uncertain(acb) || is_uncertain(bda) {
        return true;
    }
    if acb * bda < 0.0 {
        return false;
    }
    let cbd = c.cross(b).dot(d);
    let dac = d.cross(a).dot(c);
    is_uncertain(cbd) || is_uncertain(dac) || (acb * cbd >= 0.0 && acb * dac >= 0.0)
}

/// `ContainingCell(points...)`: the smallest cell with all these points, if they are on one face.
fn containing_cell<const N: usize>(points: [Point; N]) -> Option<CellId> {
    let mut cells = points.map(CellId::of);
    if cells.iter().any(|cell| cell.face() != cells[0].face()) {
        return None;
    }
    while cells.iter().any(|&cell| cell != cells[0]) {
        cells = cells.map(CellId::direct_parent);
    }
    Some(cells[0])
}

/// `S2::kMinWidth.GetMaxLevel(length)`: the last level on which all cells are at least so wide.
fn level_for_width(length: f64) -> i32 {
    if length <= 0.0 {
        return MAX_LEVEL;
    }
    /// The smallest width of a cell of level 0
    const MIN_WIDTH: f64 = 2.0 * core::f64::consts::SQRT_2 / 3.0;
    // The exponent of a number, which is between 1 and 2 times this power of 2.
    let exponent = ((MIN_WIDTH / length).to_bits() >> 52) as i32 - 1023;
    exponent.clamp(0, MAX_LEVEL)
}

/// `GetCovering(a, b, thicken_edge)`: cells of one level that cover an edge, and this level. With `thicken` they also cover
/// what is so near to the edge as 1% of its length.
fn covering(a: Point, b: Point, thicken: bool) -> (i32, Vec<CellId>) {
    const THICKENING: f64 = 0.01;
    let length = a.angle(b);
    let ideal_level = level_for_width(length * (1.0 + 2.0 * THICKENING));

    let containing = if !thicken {
        containing_cell([a, b])
    } else if ideal_level == MAX_LEVEL {
        // The numbers are not exact enough to make such a small edge thicker.
        None
    } else {
        let along = (b - a) * THICKENING;
        let across = along.cross(a).normalize() * length * THICKENING;
        let (p, q) = (a - along, b + along);
        containing_cell([p - across, p + across, q - across, q + across])
    };
    if let Some(cell) = containing.filter(|cell| cell.level() >= ideal_level - 2) {
        return (cell.level(), vec![cell]);
    }
    if ideal_level == 0 {
        // The edge can be longer than a face.
        return (0, CellId::faces().collect());
    }
    let middle = ((a + b) / 2.0).normalize();
    let level = ideal_level.min(MAX_LEVEL - 1);
    (level, CellId::of(middle).around_nearest_corner(level))
}
