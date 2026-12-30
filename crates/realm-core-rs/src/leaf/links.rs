//! `ArrayTypedLink`: links to objects of any table.

use super::child::Accessor;
use crate::abi::array::Array;
use crate::types::ObjLink;

/// Two integers for each link: the key of the table and that of the object, plus one. So the null link has zeros.
pub(crate) struct TypedLinks(Array);

fn encode(link: ObjLink) -> [i64; 2] {
    [(i64::from(link.table) + 1) & 0x7fff_ffff, link.key.wrapping_add(1)]
}

impl TypedLinks {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        TypedLinks(unsafe { Array::new(alloc) })
    }

    pub(crate) fn create(&mut self) {
        self.0.create(crate::abi::layout::NodeHeader_type_Normal, false, 0, 0) // Throws
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len() / 2
    }

    pub(crate) fn get(&self, ndx: usize) -> ObjLink {
        let table = self.0.get(2 * ndx).wrapping_sub(1) as u32 & 0x7fff_ffff;
        ObjLink::new(self.0.get(2 * ndx + 1).wrapping_sub(1), table)
    }

    pub(crate) fn set(&mut self, ndx: usize, link: ObjLink) {
        let [table, key] = encode(link);
        self.0.set(2 * ndx, table); // Throws
        self.0.set(2 * ndx + 1, key) // Throws
    }

    pub(crate) fn insert(&mut self, ndx: usize, link: ObjLink) {
        let [table, key] = encode(link);
        self.0.insert(2 * ndx, table); // Throws
        self.0.insert(2 * ndx + 1, key) // Throws
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        self.0.remove_range(2 * ndx..2 * ndx + 2) // Throws
    }

    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        self.0.move_to(&mut dst.0, 2 * ndx) // Throws
    }

    pub(crate) fn find(&self, link: ObjLink) -> Option<usize> {
        let [table, key] = encode(link);
        let mut pos = 0;
        loop {
            pos = self.0.find(table, pos..self.0.len())?;
            if pos % 2 == 0 && self.0.get(pos + 1) == key {
                return Some(pos / 2);
            }
            pos += 1;
        }
    }
}

// SAFETY: these are the functions of the array.
unsafe impl Accessor for TypedLinks {
    fn root(&self) -> &Array {
        &self.0
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.0
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.0.init_from_ref(r#ref) }
    }
}
