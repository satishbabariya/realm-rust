//! `s2polygon.cc`: loops, some of which are holes in others.

use std::collections::{HashMap, HashSet};

use super::point::Point;
use super::rect::Rect;
use super::ring::{Loop, LoopRelation};
use super::log::{log, Level, Source};

/// `S2Polygon`. It has at least one loop.
pub struct Polygon {
    /// Each loop comes before the loops in it, with its depth: loops with an odd depth are holes.
    loops: Vec<(Loop, usize)>,
    bound: Rect,
}

/// The loops in each loop, and at the end those that are in no other one.
type Children = Vec<Vec<usize>>;

impl Polygon {
    /// `static IsValid(loops, err)`: the reason if these loops do not make a polygon.
    pub fn check(loops: &[Loop]) -> Result<(), String> {
        if loops.len() > 1 {
            check_edges(loops)?;
        }
        let failed = |reason: String| {
            log(Source::Polygon, Level::Error, || reason.clone());
            Err(reason)
        };
        for (i, this) in loops.iter().enumerate() {
            if !this.is_normalized() {
                return failed(format!("Ring {i} encloses more than half the sphere"));
            }
            for (k, other) in loops.iter().enumerate().skip(i + 1) {
                if this.relation(other) == LoopRelation::Crosses {
                    return failed(format!("Ring {i} crosses ring {k}"));
                }
            }
        }
        Ok(())
    }

    /// `Init(loops)`. [`Self::check`] must have found no problem.
    pub fn new(loops: Vec<Loop>) -> Self {
        let root = loops.len();
        let mut children: Children = vec![Vec::new(); root + 1];
        for new in 0..root {
            insert(&loops, new, root, &mut children);
        }

        // The order of a walk through the tree
        let mut order = Vec::with_capacity(root);
        let mut pending: Vec<_> = children[root].iter().rev().map(|&child| (child, 0)).collect();
        while let Some((index, depth)) = pending.pop() {
            order.push((index, depth));
            pending.extend(children[index].iter().rev().map(|&child| (child, depth + 1)));
        }

        let mut loops: Vec<_> = loops.into_iter().map(Some).collect();
        let mut take = |(index, depth): (usize, usize)| {
            (loops[index].take().expect("each loop is once in the tree"), depth)
        };
        let loops: Vec<_> = order.into_iter().map(&mut take).collect();
        let shells = loops.iter().filter(|(_, depth)| depth % 2 == 0);
        let bound = shells.fold(Rect::EMPTY, |bound, (shell, _)| bound.union(shell.bound()));
        Polygon { loops, bound }
    }

    /// `loop(i)->depth()` for all loops
    pub fn depths(&self) -> impl Iterator<Item = usize> + '_ {
        self.loops.iter().map(|&(_, depth)| depth)
    }

    /// `IsNormalized(err)`: the reason if a loop has more than one point in common with the one around it.
    pub fn check_normalized(&self) -> Result<(), String> {
        let mut parent_points = HashSet::new();
        let mut last_parent = None;
        for (i, (child, depth)) in self.loops.iter().enumerate().filter(|(_, (_, depth))| *depth > 0) {
            let parent = self.loops[..i].iter().rposition(|(_, other)| other < depth).expect("it is before this loop");
            if last_parent != Some(parent) {
                parent_points = self.loops[parent].0.points().iter().map(|point| point.key()).collect();
                last_parent = Some(parent);
            }
            if child.points().iter().filter(|point| parent_points.contains(&point.key())).count() > 1 {
                return Err(format!("Ring {i} shares more than one vertex with its parent ring {parent}"));
            }
        }
        Ok(())
    }

    /// `Contains(point)`
    pub fn contains(&self, point: Point) -> bool {
        if let [(only, _)] = &*self.loops {
            return only.contains(point);
        }
        if !self.bound.contains(point) {
            return false;
        }
        let mut around = self.loops.iter().filter(|(this, _)| this.contains(point));
        // A point in a hole is in two loops.
        if self.depths().all(|depth| depth == 0) { around.next().is_some() } else { around.count() % 2 == 1 }
    }
}

/// Checks that no edge is there twice, in any direction.
fn check_edges(loops: &[Loop]) -> Result<(), String> {
    let mut edges = HashMap::new();
    for (i, this) in loops.iter().enumerate() {
        for k in 0..this.points().len() {
            let (a, b) = (this.point(k).key(), this.point(k + 1).key());
            for edge in [(a, b), (b, a)] {
                if let Some((other_loop, other_edge)) = edges.insert(edge, (i, k)) {
                    return Err(format!("Duplicate edge: ring {i}, edge {k} and ring {other_loop}, edge {other_edge}"));
                }
            }
        }
    }
    Ok(())
}

/// `InsertLoop(new_loop, parent, loop_map)`: puts a loop into the tree, below `parent`.
fn insert(loops: &[Loop], new: usize, mut parent: usize, children: &mut Children) {
    while let Some(&child) = children[parent].iter().find(|&&child| loops[child].contains_nested(&loops[new])) {
        parent = child;
    }
    let siblings = std::mem::take(&mut children[parent]);
    let (inside, mut others): (Vec<_>, Vec<_>) =
        siblings.into_iter().partition(|&child| loops[new].contains_nested(&loops[child]));
    others.push(new);
    children[parent] = others;
    children[new] = inside;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::s2::LatLng;

    fn point(lat: f64, lng: f64) -> Point {
        LatLng::from_degrees(lat, lng).to_point()
    }

    /// A circle of points around (`lat`, 0).
    fn ring(lat: f64, radius: f64, count: usize) -> Loop {
        let angle = |i| i as f64 / count as f64 * std::f64::consts::TAU;
        let points = (0..count).map(|i| point(lat + radius * angle(i).sin(), radius * angle(i).cos()));
        let mut ring = Loop::new(points.collect());
        assert_eq!(ring.check(), Ok(()));
        ring.normalize();
        ring
    }

    #[test]
    fn hole_and_island() {
        // The first and the last loop have so many points that they use an index.
        for count in [5, 3000] {
            let loops = vec![ring(0.0, 1.0, count), ring(0.0, 10.0, 8), ring(0.0, 5.0, count)];
            assert_eq!(Polygon::check(&loops), Ok(()));
            let polygon = Polygon::new(loops);
            assert_eq!(polygon.depths().collect::<Vec<_>>(), [0, 1, 2]);
            assert_eq!(polygon.check_normalized(), Ok(()));
            for (lat, inside) in [(0.0, true), (3.0, false), (7.0, true), (11.0, false), (-3.0, false), (-90.0, false)] {
                assert_eq!(polygon.contains(point(lat, 0.0)), inside, "{lat}");
            }
        }
    }

    #[test]
    fn reasons() {
        let bow_tie = Loop::new(vec![point(0.0, 0.0), point(1.0, 1.0), point(0.0, 1.0), point(1.0, 0.0)]);
        let reason = "Edges 0 and 2 cross. Edge locations in degrees: [0.0000000, 0.0000000]-[1.0000000, 1.0000000] and \
                      [0.0000000, 1.0000000]-[1.0000000, 0.0000000]";
        assert_eq!(bow_tie.check(), Err(reason.into()));

        let twice = vec![ring(0.0, 1.0, 4), ring(0.0, 1.0, 4)];
        assert_eq!(Polygon::check(&twice), Err("Duplicate edge: ring 1, edge 0 and ring 0, edge 0".into()));
        let crossing = vec![ring(0.0, 1.0, 4), ring(0.5, 1.0, 4)];
        assert_eq!(Polygon::check(&crossing), Err("Ring 0 crosses ring 1".into()));
    }
}
