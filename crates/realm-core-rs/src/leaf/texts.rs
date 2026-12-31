//! `ArrayString`: texts, which can be null.

use crate::alloc::AllocRef;
use core::mem;
use core::ops::Range;

use super::big_blobs::BigBlobs;
use super::binaries::binary_in;
use super::child::Accessor;
use super::short_texts::ShortTexts;
use super::small_blobs::SmallBlobs;
use crate::array::{Array, NodeView};
use crate::table::Table;
use crate::array::header_of;
use crate::types::NodeRef;

/// The lengths up to which a value can be in [`Format::Short`] and [`Format::Medium`]. The leaf changes to the next one when it
/// gets a longer value, and never back.
const MAX_SHORT: usize = 15;
const MAX_MEDIUM: usize = 63;

/// The header of the node says which of them it is.
enum Format {
    Short(ShortTexts),
    Medium(SmallBlobs),
    Big(BigBlobs),
    /// Where each element is in the list of all values that the column has. The spec has the ref of that.
    Enum(Array, Box<Texts>),
}
use Format::{Big, Enum, Medium, Short};

pub(crate) struct Texts {
    format: Format,
    /// The table and the index of the column in its spec, for [`Format::Enum`].
    column: Option<(&'static Table, usize)>,
}

impl Texts {
    pub(crate) fn new(alloc: AllocRef) -> Self {
        Texts { format: Short(ShortTexts::new(alloc, true)), column: None }
    }

    /// `set_spec(spec, column)`: what an attached leaf needs in a column of a table with few different values.
    pub(crate) fn set_column(&mut self, table: &'static Table, column: usize) {
        self.column = Some((table, column));
    }

    pub(crate) fn create(&mut self) {
        let Short(texts) = &mut self.format else { unreachable!("the leaf was never attached") };
        texts.create() // Throws
    }

    /// `destroy()`: frees all nodes. The leaf is as a new one then.
    pub(crate) fn destroy(&mut self) {
        let parent = self.root().parent();
        let new = ShortTexts::new(self.root().allocator(), true);
        self.root_mut().destroy_deep();
        self.format = Short(new);
        self.root_mut().set_parent(parent);
    }

    pub(crate) fn len(&self) -> usize {
        match &self.format {
            Short(texts) => texts.len(),
            Medium(blobs) => blobs.len(),
            Big(blobs) => blobs.len(),
            Enum(indexes, _) => indexes.len(),
        }
    }

    pub(crate) fn get(&self, ndx: usize) -> Option<&[u8]> {
        match &self.format {
            Short(texts) => texts.get(ndx),
            Medium(blobs) => blobs.get(ndx),
            Big(blobs) => blobs.get(ndx),
            Enum(indexes, values) => values.get(indexes.get(ndx) as usize),
        }
    }

    /// Calls `visit` with the index and the value of each element in `range` until it returns false. Returns whether it never did.
    #[inline]
    pub(crate) fn try_each<'a>(&'a self, mut range: Range<usize>, mut visit: impl FnMut(usize, Option<&'a [u8]>) -> bool) -> bool {
        match &self.format {
            Medium(blobs) if !range.is_empty() => blobs.try_each(range, visit),
            _ => range.all(|ndx| visit(ndx, self.get(ndx))),
        }
    }

    /// Changes the leaf to one that can have `value`. The order in which this makes and frees the nodes decides where they are.
    fn make_room_for(&mut self, value: Option<&[u8]>) {
        let len = value.map_or(0, <[u8]>::len);
        let to_medium = match self.format {
            Short(_) if len > MAX_SHORT => len <= MAX_MEDIUM,
            Medium(_) if len > MAX_MEDIUM => false,
            _ => return,
        };
        let parent = self.root().parent();
        let mut new = if to_medium {
            let mut new = SmallBlobs::beside(self.root(), true);
            new.create(); // Throws
            (0..self.len()).for_each(|ndx| new.push(self.get(ndx))); // Throws
            Medium(new)
        } else {
            let mut new = BigBlobs::beside(self.root(), true);
            new.create(); // Throws
            (0..self.len()).for_each(|ndx| new.push(self.get(ndx))); // Throws
            Big(new)
        };
        mem::swap(&mut self.format, &mut new);
        match &mut new {
            Medium(old) => old.destroy(),
            Short(old) => old.root_mut().destroy(),
            Big(_) | Enum(..) => unreachable!("these can have every value"),
        }
        self.root_mut().set_parent(parent);
        self.root_mut().update_parent(); // Throws
    }

    pub(crate) fn push(&mut self, value: Option<&[u8]>) {
        self.make_room_for(value); // Throws
        match &mut self.format {
            Short(texts) => texts.push(value),   // Throws
            Medium(blobs) => blobs.push(value),  // Throws
            Big(blobs) => blobs.push(value),     // Throws
            Enum(indexes, _) => {
                let ndx = indexes.len();
                indexes.push(0); // Throws
                self.set(ndx, value) // Throws
            }
        }
    }

    pub(crate) fn set(&mut self, ndx: usize, value: Option<&[u8]>) {
        self.make_room_for(value); // Throws
        match &mut self.format {
            Short(texts) => texts.set(ndx, value),   // Throws
            Medium(blobs) => blobs.set(ndx, value),  // Throws
            Big(blobs) => blobs.set(ndx, value),     // Throws
            Enum(indexes, values) => {
                let count = values.len();
                let index = values.find(value, 0..count).unwrap_or_else(|| {
                    values.push(value); // Throws
                    count
                });
                indexes.set(ndx, index as i64) // Throws
            }
        }
    }

    pub(crate) fn insert(&mut self, ndx: usize, value: Option<&[u8]>) {
        self.make_room_for(value); // Throws
        match &mut self.format {
            Short(texts) => texts.insert(ndx, value),   // Throws
            Medium(blobs) => blobs.insert(ndx, value),  // Throws
            Big(blobs) => blobs.insert(ndx, value),     // Throws
            Enum(indexes, _) => {
                indexes.insert(ndx, 0); // Throws
                self.set(ndx, value) // Throws
            }
        }
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        match &mut self.format {
            Short(texts) => texts.remove(ndx),        // Throws
            Medium(blobs) => blobs.remove(ndx),       // Throws
            Big(blobs) => blobs.remove(ndx),          // Throws
            Enum(indexes, _) => indexes.remove(ndx),  // Throws
        }
    }

    pub(crate) fn clear(&mut self) {
        match &mut self.format {
            Short(texts) => texts.truncate(0),        // Throws
            Medium(blobs) => blobs.clear(),           // Throws
            Big(blobs) => blobs.truncate(0),          // Throws
            Enum(indexes, _) => indexes.truncate(0),  // Throws
        }
    }

    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        (ndx..self.len()).for_each(|ndx| dst.push(self.get(ndx))); // Throws
        match &mut self.format {
            Short(texts) => texts.truncate(ndx),   // Throws
            Medium(blobs) => blobs.truncate(ndx),  // Throws
            Big(blobs) => blobs.truncate(ndx),     // Throws
            Enum(..) => std::process::abort(),     // As in C++, which has no list of values in a new file
        }
    }

    /// The first element of `range` that is `value`.
    pub(crate) fn find(&self, value: Option<&[u8]>, range: Range<usize>) -> Option<usize> {
        match &self.format {
            Short(texts) => texts.find(value, range),
            Medium(blobs) => blobs.find(value, range),
            Big(blobs) => blobs.find(value, range),
            Enum(indexes, values) => {
                let index = values.find(value, 0..values.len())?;
                indexes.find(index as i64, range)
            }
        }
    }

    /// The values that the column has.
    fn values(&self) -> Box<Texts> {
        let (table, column) = self.column.expect("the leaf has the column of its table");
        let place = table.enum_values_place(column);
        let mut values = Box::new(Texts::new(self.root().allocator()));
        values.init_from_ref(place.child().expect("the column has a leaf of values"));
        values.root_mut().set_parent(place);
        values
    }
}

impl Accessor for Texts {
    fn root(&self) -> &Array {
        match &self.format {
            Short(texts) => texts.root(),
            Medium(blobs) => blobs.root(),
            Big(blobs) => blobs.root(),
            Enum(indexes, _) => indexes,
        }
    }
    fn root_mut(&mut self) -> &mut Array {
        match &mut self.format {
            Short(texts) => texts.root_mut(),
            Medium(blobs) => blobs.root_mut(),
            Big(blobs) => blobs.root_mut(),
            Enum(indexes, _) => indexes,
        }
    }
    fn init_from_ref(&mut self, r#ref: NodeRef) {
        let root = self.root();
        let (alloc, parent) = (root.allocator(), root.parent());
        let header = header_of(r#ref, alloc);
        match (&mut self.format, header.has_refs(), header.context_flag()) {
            (Short(texts), false, _) if header.is_multiply() => return texts.init_from_ref(r#ref),
            (Medium(blobs), true, false) => return blobs.init_from_ref(r#ref),
            (Big(blobs), true, true) => return blobs.init_from_ref(r#ref),
            _ => {}
        }
        self.format = if !header.has_refs() && header.is_multiply() {
            Short(ShortTexts::new(alloc, true))
        } else if !header.has_refs() {
            Enum(Array::new(alloc), self.values())
        } else if header.context_flag() {
            Big(BigBlobs::beside(self.root(), true))
        } else {
            Medium(SmallBlobs::beside(self.root(), true))
        };
        match &mut self.format {
            Short(texts) => texts.init_from_ref(r#ref),
            Medium(blobs) => blobs.init_from_ref(r#ref),
            Big(blobs) => blobs.init_from_ref(r#ref),
            Enum(indexes, _) => indexes.init_from_ref(r#ref),
        }
        self.root_mut().set_parent(parent);
    }
}

/// As [`Texts::get`], for a leaf at `node` whose texts are not in a list for the column.
pub(crate) fn text_in(node: NodeView<'_>, ndx: usize) -> Option<&[u8]> {
    if !node.header.has_refs() {
        return ShortTexts::get_in(node, ndx);
    }
    // The last byte is a 0.
    binary_in(node, ndx).and_then(|text| text.split_last()).map(|(_, text)| text)
}
