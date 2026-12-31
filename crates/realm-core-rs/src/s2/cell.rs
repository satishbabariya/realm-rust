//! `s2cellid.cc` and `s2cell.cc`: a square of a grid on the sphere.
//!
//! The sphere is projected to the six faces of a cube, and each face is divided into four squares again and again. The
//! number of a cell has three bits for the face, two bits for each level, a 1, and zeros. So the numbers of all cells in a
//! cell are around its own.

use super::point::Point;

pub const MAX_LEVEL: i32 = 30;
/// The number of the smallest cells along the edge of a face.
const MAX_SIZE: i32 = 1 << MAX_LEVEL;

/// The bits of an orientation: the axes are swapped, and they are inverted.
const SWAP: u8 = 1;
const INVERT: u8 = 2;

/// The curve through the four parts of a square: for each orientation the parts in order, as `i * 2 + j`.
const POSITION_TO_IJ: [[u8; 4]; 4] = [[0, 1, 3, 2], [0, 2, 3, 1], [3, 2, 0, 1], [3, 1, 0, 2]];
/// By what the orientation of each part is different.
const POSITION_TO_ORIENTATION: [u8; 4] = [SWAP, 0, 0, INVERT + SWAP];

/// Four levels of the curve at once.
struct Lookup {
    /// From `i` and `j` (4 bits each) and the orientation to the position and the new orientation.
    position: [u16; 1024],
    /// The other way.
    ij: [u16; 1024],
}

static LOOKUP: Lookup = {
    let mut lookup = Lookup { position: [0; 1024], ij: [0; 1024] };
    let mut start = 0;
    while start < 1024 {
        let (position, first_orientation) = (start >> 2, start & 3);
        let (mut i, mut j, mut orientation, mut level) = (0, 0, first_orientation, 4);
        while level > 0 {
            level -= 1;
            let part = (position >> (2 * level)) & 3;
            let ij = POSITION_TO_IJ[orientation][part] as usize;
            i = i << 1 | ij >> 1;
            j = j << 1 | ij & 1;
            orientation ^= POSITION_TO_ORIENTATION[part] as usize;
        }
        let ij = i << 4 | j;
        lookup.position[ij << 2 | first_orientation] = (position << 2 | orientation) as u16;
        lookup.ij[start] = (ij << 2 | orientation) as u16;
        start += 1;
    }
    lookup
};

/// `S2::STtoUV(s)`: from the place on a face of the grid to that on a face of the cube.
fn st_to_uv(s: f64) -> f64 {
    if s >= 0.5 {
        (1.0 / 3.0) * (4.0 * s * s - 1.0)
    } else {
        (1.0 / 3.0) * (1.0 - 4.0 * (1.0 - s) * (1.0 - s))
    }
}

/// `S2::UVtoST(u)`
fn uv_to_st(u: f64) -> f64 {
    if u >= 0.0 {
        0.5 * (1.0 + 3.0 * u).sqrt()
    } else {
        1.0 - 0.5 * (1.0 - 3.0 * u).sqrt()
    }
}

/// `S2CellId::STtoIJ(s)`: the nearest of the smallest cells.
fn st_to_ij(s: f64) -> i32 {
    ((f64::from(MAX_SIZE) * s - 0.5).round_ties_even() as i32).clamp(0, MAX_SIZE - 1)
}

/// `S2::FaceUVtoXYZ(face, u, v)`: a point on the cube.
fn uv_to_point(face: u8, u: f64, v: f64) -> Point {
    Point(match face {
        0 => [1.0, u, v],
        1 => [-u, 1.0, v],
        2 => [-u, -v, 1.0],
        3 => [-1.0, -v, -u],
        4 => [v, -1.0, -u],
        _ => [v, u, -1.0],
    })
}

/// `S2::XYZtoFaceUV(point)`: the face and the place on it.
fn point_to_uv(point: Point) -> (u8, f64, f64) {
    let axis = point.largest_component();
    let [x, y, z] = point.0;
    match (axis, point.0[axis] < 0.0) {
        (0, false) => (0, y / x, z / x),
        (1, false) => (1, -x / y, z / y),
        (2, false) => (2, -x / z, -y / z),
        (0, true) => (3, z / x, y / x),
        (1, true) => (4, z / y, -x / y),
        _ => (5, -y / z, -x / z),
    }
}

/// `S2CellId`: the number of a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CellId(u64);

impl CellId {
    /// The smallest cell with this point, which can have any length.
    pub fn of(point: Point) -> Self {
        let (face, u, v) = point_to_uv(point);
        Self::of_ij(face, st_to_ij(uv_to_st(u)), st_to_ij(uv_to_st(v)))
    }

    /// The six faces.
    pub fn faces() -> impl Iterator<Item = Self> {
        (0..6).map(|face| CellId(face << 61 | 1 << 60))
    }

    /// `FromFaceIJ(face, i, j)`: a cell of the last level.
    fn of_ij(face: u8, i: i32, j: i32) -> Self {
        let mut position = u64::from(face) << 60;
        let mut orientation = usize::from(face & SWAP);
        for shift in (0..32).step_by(4).rev() {
            let index = ((i >> shift & 15) << 6 | (j >> shift & 15) << 2) as usize | orientation;
            let next = LOOKUP.position[index];
            position |= u64::from(next >> 2) << (2 * shift);
            orientation = usize::from(next & 3);
        }
        CellId(position << 1 | 1)
    }

    /// `FromFaceIJWrap(face, i, j)`: like [`Self::of_ij`], but the place can be on the next face.
    fn of_ij_beyond(face: u8, i: i32, j: i32) -> Self {
        let place = |i: i32| 1.0 / f64::from(MAX_SIZE) * f64::from(2 * (i.clamp(-1, MAX_SIZE) - MAX_SIZE / 2) + 1);
        let (face, u, v) = point_to_uv(uv_to_point(face, place(i), place(j)));
        let to_ij = |u: f64| st_to_ij(0.5 * (u + 1.0));
        Self::of_ij(face, to_ij(u), to_ij(v))
    }

    /// `ToFaceIJOrientation()`: the place of one of the smallest cells in this cell, and the orientation of this cell.
    fn to_ij(self) -> (i32, i32, u8) {
        let (mut i, mut j) = (0, 0);
        let mut orientation = usize::from(self.face() & SWAP);
        for step in (0..8).rev() {
            // The first step has only two levels.
            let mask = if step == 7 { 15 } else { 255 };
            let position = (self.0 >> (8 * step + 1)) as usize & mask;
            let next = LOOKUP.ij[position << 2 | orientation];
            i = i << 4 | i32::from(next >> 6);
            j = j << 4 | i32::from(next >> 2 & 15);
            orientation = usize::from(next & 3);
        }
        // The rest of the number below this cell swaps the axes for each second level.
        if self.last_bit() & 0x1111_1111_1111_1110 != 0 {
            orientation ^= usize::from(SWAP);
        }
        (i, j, orientation as u8)
    }

    pub fn face(self) -> u8 {
        (self.0 >> 61) as u8
    }

    /// The last bit that is set.
    fn last_bit(self) -> u64 {
        self.0 & self.0.wrapping_neg()
    }

    pub fn level(self) -> i32 {
        MAX_LEVEL - self.0.trailing_zeros() as i32 / 2
    }

    pub fn is_leaf(self) -> bool {
        self.0 & 1 != 0
    }

    /// The cell of `level` that this one is in.
    pub fn parent(self, level: i32) -> Self {
        self.with_last_bit(1 << (2 * (MAX_LEVEL - level)))
    }

    /// The cell of the level before that this one is in.
    pub fn direct_parent(self) -> Self {
        self.with_last_bit(self.last_bit() << 2)
    }

    fn with_last_bit(self, bit: u64) -> Self {
        CellId(self.0 & bit.wrapping_neg() | bit)
    }

    /// The numbers of the first and the last of the smallest cells in this one.
    pub fn range(self) -> (Self, Self) {
        let others = self.last_bit() - 1;
        (CellId(self.0 - others), CellId(self.0 + others))
    }

    /// The four cells of the next level in this one.
    fn children(self) -> [Self; 4] {
        let bit = self.last_bit() >> 2;
        [0, 1, 2, 3].map(|part| CellId(self.0 - 3 * bit + 2 * part * bit))
    }

    /// `AppendVertexNeighbors(level, output)`: the cells of `level` around the corner that is nearest to this cell. There are
    /// three at a corner of the cube, else four.
    pub fn around_nearest_corner(self, level: i32) -> Vec<Self> {
        let (i, j, _) = self.to_ij();
        let half = 1 << (MAX_LEVEL - level - 1);
        let neighbor = |i: i32| if i & half != 0 { i + 2 * half } else { i - 2 * half };
        let is_on_face = |i: i32| (0..MAX_SIZE).contains(&i);
        let cell = |i, j, same_face| {
            let make = if same_face { Self::of_ij } else { Self::of_ij_beyond };
            make(self.face(), i, j).parent(level)
        };

        let (next_i, next_j) = (neighbor(i), neighbor(j));
        let (same_i, same_j) = (is_on_face(next_i), is_on_face(next_j));
        let mut cells = vec![self.parent(level), cell(next_i, j, same_i), cell(i, next_j, same_j)];
        if same_i || same_j {
            cells.push(cell(next_i, next_j, same_i && same_j));
        }
        cells
    }
}

/// `S2Cell`: a cell with its corners.
pub struct Cell {
    pub id: CellId,
    orientation: u8,
    /// The lower and the upper limit for each axis of the face.
    uv: [[f64; 2]; 2],
}

impl Cell {
    pub fn new(id: CellId) -> Self {
        let (i, j, orientation) = id.to_ij();
        let size = 1 << (MAX_LEVEL - id.level());
        let uv = [i, j].map(|i| {
            let low = i & -size;
            [low, low + size].map(|i| st_to_uv(1.0 / f64::from(MAX_SIZE) * f64::from(i)))
        });
        Cell { id, orientation, uv }
    }

    /// `Subdivide(children)`. The cell is not one of the smallest.
    pub fn children(&self) -> [Cell; 4] {
        let (i, j, _) = self.id.to_ij();
        let odd = (i ^ (self.id.0 as i32 >> 2)) & 1 != 0;
        let middle = [i, j].map(|i| st_to_uv(0.5 / f64::from(MAX_SIZE) * f64::from(2 * i + if odd { 2 } else { 0 })));
        let ids = self.id.children();
        core::array::from_fn(|part| {
            let ij = usize::from(POSITION_TO_IJ[usize::from(self.orientation)][part]);
            let mut uv = self.uv;
            uv[0][1 - (ij >> 1)] = middle[0];
            uv[1][1 - (ij & 1)] = middle[1];
            Cell { id: ids[part], orientation: self.orientation ^ POSITION_TO_ORIENTATION[part], uv }
        })
    }

    /// The corners counterclockwise.
    pub fn corners(&self) -> [Point; 4] {
        let [u, v] = self.uv;
        [(0, 0), (1, 0), (1, 1), (0, 1)].map(|(i, j)| uv_to_point(self.id.face(), u[i], v[j]).normalize())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_and_numbers() {
        for face in 0..6 {
            for (i, j) in [(0, 0), (MAX_SIZE - 1, 5), (123_456_789, 987_654_321), (MAX_SIZE / 2, MAX_SIZE - 1)] {
                let id = CellId::of_ij(face, i, j);
                assert!(id.is_leaf() && id.level() == MAX_LEVEL && id.face() == face);
                assert_eq!((id.to_ij().0, id.to_ij().1), (i, j));
            }
        }
    }

    #[test]
    fn children_are_in_the_range_of_the_parent() {
        let id = CellId::of(Point([0.1, -0.7, 0.3]));
        for level in 0..MAX_LEVEL {
            let parent = id.parent(level);
            assert_eq!(parent.level(), level);
            let (first, last) = parent.range();
            assert!(first <= id && id <= last);
            for child in Cell::new(parent).children() {
                let same = Cell::new(child.id);
                assert_eq!((same.orientation, same.uv), (child.orientation, child.uv));
                assert_eq!(child.id.direct_parent(), parent);
            }
        }
    }
}
