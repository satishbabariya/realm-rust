//! The set of values of an `IN` condition: a `std::unordered_set`.
//!
//! The description of a query shows the values in the order of the set, so this has the order of the one in libstdc++. The
//! buckets are in one list. A new value goes to the start of its bucket, or to the start of the list if its bucket is empty.

use crate::string_data::hash_bytes;

/// `std::hash<T>`
pub(crate) trait Needle: Clone + PartialEq {
    fn hash(&self) -> usize;
}

impl Needle for i64 {
    fn hash(&self) -> usize {
        *self as usize
    }
}

impl<T: Needle> Needle for Option<T> {
    fn hash(&self) -> usize {
        self.as_ref().map_or(-3333_i64 as usize, T::hash)
    }
}

/// A text, or null, as a `StringData`.
#[derive(Clone, PartialEq)]
pub(crate) struct Text(pub(crate) Option<Box<[u8]>>);

impl Text {
    pub(crate) fn new(text: Option<&[u8]>) -> Self {
        Text(text.map(Box::from))
    }

    fn hash_of(text: Option<&[u8]>) -> usize {
        text.map_or(0, hash_bytes)
    }
}

impl Needle for Text {
    fn hash(&self) -> usize {
        Self::hash_of(self.0.as_deref())
    }
}

/// The numbers of buckets as a set grows by one value at a time.
const BUCKET_COUNTS: [usize; 28] = [
    13, 29, 59, 127, 257, 541, 1109, 2357, 5087, 10273, 20753, 42043, 85229, 172933, 351061, 712697, 1447153, 2938679, 5967347,
    12117689, 24607243, 49969847, 101473717, 206062531, 418451333, 849749479, 1725587117, 3504151727,
];

/// What comes before an element in the list.
#[derive(Clone, Copy)]
enum Before {
    Start,
    Element(usize),
}

#[derive(Clone)]
struct Element<T> {
    value: T,
    next: Option<usize>,
}

#[derive(Clone)]
pub(crate) struct Needles<T> {
    elements: Vec<Element<T>>,
    first: Option<usize>,
    /// What comes before the first element of each bucket.
    buckets: Vec<Option<Before>>,
}

impl<T> Default for Needles<T> {
    fn default() -> Self {
        Needles { elements: Vec::new(), first: None, buckets: Vec::new() }
    }
}

impl<T> Needles<T> {

    pub(crate) fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    fn next(&mut self, before: Before) -> &mut Option<usize> {
        match before {
            Before::Start => &mut self.first,
            Before::Element(ndx) => &mut self.elements[ndx].next,
        }
    }

    /// The values in the order of the set.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        core::iter::successors(self.first, |&ndx| self.elements[ndx].next).map(|ndx| &self.elements[ndx].value)
    }
}

impl<T: Needle> Needles<T> {
    fn bucket(&self, ndx: usize) -> usize {
        self.elements[ndx].value.hash() % self.buckets.len()
    }

    /// Whether `is_match` is true for a value with this hash.
    fn has(&self, hash: usize, is_match: impl Fn(&T) -> bool) -> bool {
        if self.is_empty() {
            return false;
        }
        let bucket = hash % self.buckets.len();
        let mut next = match self.buckets[bucket] {
            None => None,
            Some(Before::Start) => self.first,
            Some(Before::Element(ndx)) => self.elements[ndx].next,
        };
        while let Some(ndx) = next.filter(|&ndx| self.bucket(ndx) == bucket) {
            if is_match(&self.elements[ndx].value) {
                return true;
            }
            next = self.elements[ndx].next;
        }
        false
    }

    pub(crate) fn contains(&self, value: &T) -> bool {
        self.has(value.hash(), |other| other == value)
    }

    pub(crate) fn insert(&mut self, value: T) {
        if self.contains(&value) {
            return;
        }
        if self.elements.len() == self.buckets.len() {
            self.rehash();
        }
        self.elements.push(Element { value, next: None });
        self.link(self.elements.len() - 1);
    }

    /// Puts the element, which is not in the list, at the start of its bucket.
    fn link(&mut self, ndx: usize) {
        let bucket = self.bucket(ndx);
        let before = self.buckets[bucket].unwrap_or(Before::Start);
        let next = self.next(before).replace(ndx);
        self.elements[ndx].next = next;
        if self.buckets[bucket].is_none() {
            self.buckets[bucket] = Some(Before::Start);
            if let Some(next) = next {
                let bucket = self.bucket(next);
                self.buckets[bucket] = Some(Before::Element(ndx));
            }
        }
    }

    fn rehash(&mut self) {
        let count = BUCKET_COUNTS.into_iter().find(|&count| count > self.buckets.len()).expect("the memory is not this large");
        self.buckets.clear();
        self.buckets.resize(count, None);
        let mut next = self.first.take();
        while let Some(ndx) = next {
            next = self.elements[ndx].next;
            self.link(ndx);
        }
    }
}

impl Needles<Text> {
    pub(crate) fn contains_text(&self, text: Option<&[u8]>) -> bool {
        self.has(Text::hash_of(text), |other| other.0.as_deref() == text)
    }

    /// The copy of `StringNode<Equal>`: it inserts the values in the order of the set.
    pub(crate) fn reinserted(&self) -> Self {
        let mut copy = Self::default();
        self.iter().for_each(|text| copy.insert(text.clone()));
        copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_set_has_the_newest_value_first() {
        let mut set = Needles::default();
        (1..=5_i64).for_each(|value| set.insert(value));
        set.insert(3);
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), [5, 4, 3, 2, 1]);
    }

    #[test]
    fn values_of_one_bucket_are_together() {
        let mut set = Needles::default();
        [1_i64, 2, 14].into_iter().for_each(|value| set.insert(value));
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), [2, 14, 1]);
    }

    #[test]
    fn grows() {
        let mut set = Needles::default();
        (0..14_i64).for_each(|value| set.insert(value));
        // The 14th value makes the buckets anew, which turns the order around.
        assert_eq!(set.iter().copied().collect::<Vec<_>>(), [13, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert!((0..14).all(|value| set.contains(&value)) && !set.contains(&29));
    }
}
