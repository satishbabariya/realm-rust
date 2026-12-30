//! `ArrayMixed`: values of any type, also nested collections.
//!
//! | slot | what it has |
//! |---|---|
//! | 0 | a [`Word`] for each element |
//! | 1 | large integers, floats and doubles as integers, and keys of objects |
//! | 2 | timestamps, decimals and typed links, as two integers each |
//! | 3 | texts and binaries, and the bytes of an `ObjectId` or a `UUID` |
//! | 4 | the refs of nested collections |
//! | 5 | the keys of nested collections |
//!
//! There are no gaps in the slots from 1 to 4: when an element goes, the last one of its slot takes its place there, and the word
//! that refers to that one changes. The file has this order.

use core::cell::OnceCell;
use core::ops::Range;

use super::child::{attach, Accessor, Child};
use super::texts::Texts;
use crate::abi::array::{Array, OwnedNode};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::mixed::{compare, data_types_are_comparable};
use crate::types::data_type as ty;
use crate::types::{Mixed, StringData};

const WORDS: usize = 0;
const INTS: usize = 1;
const PAIRS: usize = 2;
const TEXTS: usize = 3;
const REFS: usize = 4;
const KEYS: usize = 5;
const SLOTS: usize = 6;

const NORMAL: i32 = L::NodeHeader_type_Normal;
const HAS_REFS: i32 = L::NodeHeader_type_HasRefs;

// What a slot has for null, in files where a column got the type `Mixed` later.
const NULL_FLOAT: u32 = 0x7fc0_00aa;
const NULL_DOUBLE: u64 = 0x7ff8_0000_0000_00aa;
const NULL_OBJ_KEY: i64 = -1;
const NULL_TABLE_KEY: u32 = u32::MAX >> 1;

/// `value << 8 | slot << 5 | type + 1`, or 0 for null. The value is the element itself, for small integers and bools, or where it
/// is in the slot.
#[derive(Clone, Copy, PartialEq)]
struct Word(i64);

impl Word {
    const NULL: Word = Word(0);
    const TYPE_MASK: i64 = 0b0001_1111;
    const SLOT_SHIFT: u32 = 5;
    const VALUE_SHIFT: u32 = 8;

    /// A word that has the value itself.
    fn inline(data_type: i32, value: i64) -> Word {
        Word((value << Self::VALUE_SHIFT) + i64::from(data_type) + 1)
    }

    fn indexed(data_type: i32, slot: usize, ndx: usize) -> Word {
        Word(Word::inline(data_type, ndx as i64).0 | (slot as i64) << Self::SLOT_SHIFT)
    }

    fn with_index(self, ndx: usize) -> Word {
        Word((ndx << Self::VALUE_SHIFT) as i64 | (self.0 & 0xff))
    }

    /// -1 for null.
    fn data_type(self) -> i32 {
        ((self.0 & Self::TYPE_MASK) - 1) as i32
    }

    /// 0 if the word has the value itself.
    fn slot(self) -> usize {
        ((self.0 >> Self::SLOT_SHIFT) & 0b111) as usize
    }

    fn value(self) -> i64 {
        self.0 >> Self::VALUE_SHIFT
    }

    fn index(self) -> usize {
        self.value() as usize
    }
}

/// The slots from 1 to 4 are attached when they are used for the first time.
pub(crate) struct MixedValues {
    root: Array,
    words: Array,
    ints: OnceCell<Array>,
    pairs: OnceCell<Array>,
    texts: OnceCell<Texts>,
    refs: OnceCell<Array>,
}

/// The accessor of a slot that has a node.
fn slot<'a, T: Accessor>(cell: &'a OnceCell<T>, root: &Array, ndx: usize, new: impl FnOnce() -> T) -> &'a T {
    cell.get_or_init(|| {
        let mut part = new();
        attach(&mut part, root, ndx);
        part
    })
}

/// The accessor of a slot for changes. If it has no node, it gets one.
fn slot_mut<'a, T: Accessor>(
    cell: &'a mut OnceCell<T>,
    root: &'a mut Array,
    ndx: usize,
    new: impl FnOnce(&Array) -> T,
    create: impl FnOnce(&mut T),
) -> Child<'a, T> {
    let is_empty = cell.get().is_none() && root.get(ndx) == 0;
    if is_empty {
        cell.get_or_init(|| new(root));
    } else {
        slot(cell, root, ndx, || new(root));
    }
    let mut part = Child::new(cell.get_mut().expect("the slot has an accessor"), root, ndx);
    if is_empty {
        create(&mut part); // Throws
        part.root_mut().update_parent(); // Throws
    }
    part
}

fn new_texts(array: &Array) -> Texts {
    // SAFETY: the allocator of a valid array is valid. All accessors of an allocator go before it.
    unsafe { Texts::new(array.allocator()) }
}

impl MixedValues {
    /// # Safety
    /// As for [`Array::new`].
    pub(crate) unsafe fn new(alloc: *const u8) -> Self {
        // SAFETY: same contract.
        let (root, words) = unsafe { (Array::new(alloc), Array::new(alloc)) };
        MixedValues {
            root,
            words,
            ints: OnceCell::new(),
            pairs: OnceCell::new(),
            texts: OnceCell::new(),
            refs: OnceCell::new(),
        }
    }

    pub(crate) fn create(&mut self) {
        self.root.create(HAS_REFS, false, SLOTS, 0); // Throws
        self.words.create(NORMAL, false, 0, 0); // Throws
        self.root.set(WORDS, self.words.node_ref() as i64); // Throws
    }

    fn words_mut(&mut self) -> Child<'_, Array> {
        Child::new(&mut self.words, &mut self.root, WORDS)
    }

    fn ints(&self) -> &Array {
        slot(&self.ints, &self.root, INTS, || self.root.sibling())
    }

    fn ints_mut(&mut self) -> Child<'_, Array> {
        let create = |ints: &mut Array| ints.create(NORMAL, false, 0, 0);
        slot_mut(&mut self.ints, &mut self.root, INTS, Array::sibling, create) // Throws
    }

    /// Two integers.
    fn pair(&self, ndx: usize) -> (i64, i64) {
        let pairs = slot(&self.pairs, &self.root, PAIRS, || self.root.sibling());
        (pairs.get(2 * ndx), pairs.get(2 * ndx + 1))
    }

    fn pairs_mut(&mut self) -> Child<'_, Array> {
        let create = |pairs: &mut Array| pairs.create(NORMAL, false, 0, 0);
        slot_mut(&mut self.pairs, &mut self.root, PAIRS, Array::sibling, create) // Throws
    }

    fn text(&self, ndx: usize) -> Option<&[u8]> {
        slot(&self.texts, &self.root, TEXTS, || new_texts(&self.root)).get(ndx)
    }

    fn texts_mut(&mut self) -> Child<'_, Texts> {
        slot_mut(&mut self.texts, &mut self.root, TEXTS, new_texts, Texts::create) // Throws
    }

    fn refs(&self) -> &Array {
        slot(&self.refs, &self.root, REFS, || self.root.sibling())
    }

    fn refs_mut(&mut self) -> Child<'_, Array> {
        self.make_slot(REFS); // Throws
        let create = |refs: &mut Array| refs.create(HAS_REFS, false, 0, 0);
        slot_mut(&mut self.refs, &mut self.root, REFS, Array::sibling, create) // Throws
    }

    /// Old files have leaves without the last slots.
    fn make_slot(&mut self, ndx: usize) {
        while self.root.len() <= ndx {
            self.root.push(0); // Throws
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.words.len()
    }

    #[inline]
    fn word(&self, ndx: usize) -> Word {
        Word(self.words.get(ndx))
    }

    /// The data of a text or a binary is in the leaf.
    pub(crate) fn get(&self, ndx: usize) -> Mixed {
        let word = self.word(ndx);
        let ndx = word.index();
        let data_type = word.data_type();
        let value = |low: i64, high: u64| Mixed::new(data_type, [low as u64, high]);
        let id = |len: usize| {
            let mut bytes = [0; 16];
            bytes[..len].copy_from_slice(&self.text(ndx).unwrap_or_default()[..len]);
            let bits = u128::from_le_bytes(bytes);
            value(bits as i64, (bits >> 64) as u64)
        };
        match data_type {
            _ if word == Word::NULL => Mixed::NULL,
            ty::INT if word.slot() == 0 => value(word.value(), 0),
            ty::INT => value(self.ints().get(ndx), 0),
            ty::BOOL => Mixed::from_bool(word.value() != 0),
            ty::FLOAT => match self.ints().get(ndx) as u32 {
                NULL_FLOAT => Mixed::NULL,
                bits => value(bits.into(), 0),
            },
            ty::DOUBLE => match self.ints().get(ndx) {
                bits if bits as u64 == NULL_DOUBLE => Mixed::NULL,
                bits => value(bits, 0),
            },
            ty::LINK => match self.ints().get(ndx) {
                NULL_OBJ_KEY => Mixed::NULL,
                key => value(key, 0),
            },
            ty::STRING | ty::BINARY => match self.text(ndx) {
                Some(text) => {
                    let StringData { data, size } = StringData::of(text);
                    Mixed::new(data_type, [data as u64, size as u64])
                }
                None => Mixed::NULL,
            },
            ty::OBJECT_ID => id(L::ObjectId_SIZE),
            ty::UUID => id(L::UUID_SIZE),
            ty::TIMESTAMP => {
                let (seconds, nanoseconds) = self.pair(ndx);
                value(seconds, u64::from(nanoseconds as u32))
            }
            ty::DECIMAL => {
                let (low, high) = self.pair(ndx);
                let decimal = Decimal128 { w: [low as u64, high as u64] };
                if decimal.is_null() { Mixed::NULL } else { value(low, high as u64) }
            }
            ty::TYPED_LINK => {
                let (table, key) = self.pair(ndx);
                let is_null = table as u32 == NULL_TABLE_KEY || key == NULL_OBJ_KEY;
                if is_null { Mixed::NULL } else { value(key, u64::from(table as u32)) }
            }
            _ if word.slot() == REFS => value(self.refs().get(ndx), 0),
            _ => Mixed::NULL,
        }
    }

    /// The word for `value`, which gets a place in a slot if it needs that.
    ///
    /// # Safety
    /// The data of a text or a binary must be readable, and not be in this leaf.
    unsafe fn store(&mut self, value: &Mixed) -> Word {
        if value.is_null() {
            return Word::NULL;
        }
        let data_type = value.data_type();
        let [low, high] = value.w;
        let push = |slot: usize, mut array: Child<'_, Array>, values: &[i64]| {
            let ndx = array.len() / values.len();
            values.iter().for_each(|&value| array.push(value)); // Throws
            Word::indexed(data_type, slot, ndx)
        };
        let push_text = |mut texts: Child<'_, Texts>, text: Option<&[u8]>| {
            let ndx = texts.len();
            texts.push(text); // Throws
            Word::indexed(data_type, TEXTS, ndx)
        };
        match data_type {
            ty::INT if i32::try_from(value.int_val()).is_ok() => Word::inline(data_type, value.int_val()),
            ty::INT | ty::DOUBLE | ty::LINK => push(INTS, self.ints_mut(), &[low as i64]), // Throws
            ty::BOOL => Word::inline(data_type, i64::from(low as u8 != 0)),
            ty::FLOAT => push(INTS, self.ints_mut(), &[i64::from(low as u32)]), // Throws
            // SAFETY: same contract.
            ty::STRING | ty::BINARY => push_text(self.texts_mut(), unsafe { value.get_string().as_bytes() }), // Throws
            ty::OBJECT_ID => push_text(self.texts_mut(), Some(&value.payload_bytes()[..L::ObjectId_SIZE])), // Throws
            ty::UUID => push_text(self.texts_mut(), Some(&value.payload_bytes()[..L::UUID_SIZE])), // Throws
            ty::TIMESTAMP => push(PAIRS, self.pairs_mut(), &[low as i64, i64::from(high as i32)]), // Throws
            ty::DECIMAL => push(PAIRS, self.pairs_mut(), &[low as i64, high as i64]), // Throws
            // The table is first here, but not in the value.
            ty::TYPED_LINK => push(PAIRS, self.pairs_mut(), &[i64::from(high as u32), low as i64]), // Throws
            _ => push(REFS, self.refs_mut(), &[low as i64]), // Throws
        }
    }

    /// # Safety
    /// As for [`store`](Self::store).
    pub(crate) unsafe fn push(&mut self, value: &Mixed) {
        // SAFETY: same contract.
        let word = unsafe { self.store(value) }; // Throws
        self.words_mut().push(word.0) // Throws
    }

    /// A nested collection in the element goes, with its key, if it gets a value of another type.
    ///
    /// # Safety
    /// As for [`store`](Self::store).
    pub(crate) unsafe fn set(&mut self, ndx: usize, value: &Mixed) {
        let old = self.word(ndx);
        let goes = !value.is_type(old.data_type());
        if !value.is_null() || old != Word::NULL {
            self.remove_payload(ndx, goes || value.is_null()); // Throws
            // SAFETY: same contract.
            let word = unsafe { self.store(value) }; // Throws
            self.words_mut().set(ndx, word.0) // Throws
        }
        if goes {
            self.change_keys(|keys| {
                if ndx < keys.len() {
                    keys.set(ndx, 0) // Throws
                }
            });
        }
    }

    /// # Safety
    /// As for [`store`](Self::store).
    pub(crate) unsafe fn insert(&mut self, ndx: usize, value: &Mixed) {
        // SAFETY: same contract.
        let word = unsafe { self.store(value) }; // Throws
        self.words_mut().insert(ndx, word.0); // Throws
        // There can be fewer keys than elements. C++ makes the array one longer then too, but writes the 0 outside of it, and the
        // last key has what was in the memory before.
        self.change_keys(|keys| keys.insert(ndx.min(keys.len()), 0)) // Throws
    }

    pub(crate) fn remove(&mut self, ndx: usize) {
        self.remove_payload(ndx, true); // Throws
        self.words_mut().remove(ndx); // Throws
        self.change_keys(|keys| {
            if ndx < keys.len() {
                keys.remove(ndx) // Throws
            }
        })
    }

    /// As in C++, this does not free the node of a slot that has not been used since the leaf was attached.
    pub(crate) fn clear(&mut self) {
        self.words_mut().truncate(0); // Throws
        self.ints.take().iter_mut().for_each(Array::destroy);
        self.pairs.take().iter_mut().for_each(Array::destroy);
        self.texts.take().iter_mut().for_each(Texts::destroy);
        self.refs.take().iter_mut().for_each(Array::destroy_deep);
        for ndx in INTS..self.root.len() {
            if ndx == KEYS {
                drop(self.root.disown(KEYS));
            }
            self.root.set(ndx, 0); // Throws
        }
    }

    /// Moves the elements from `ndx` to the end of `dst`. The nested collections stay as they are.
    pub(crate) fn move_to(&mut self, dst: &mut Self, ndx: usize) {
        let (len, old_dst_len) = (self.len(), dst.len());
        for i in ndx..len {
            // SAFETY: the data is in this leaf, which does not change here.
            unsafe { dst.push(&self.get(i)) } // Throws
        }
        self.change_keys(|keys| {
            dst.ensure_keys(); // Throws
            for (to, from) in (old_dst_len..).zip(ndx..len) {
                dst.set_key(to, if from < keys.len() { keys.get(from) } else { 0 }); // Throws
            }
            // This copies the node if it is from another version, also if nothing goes.
            if ndx <= keys.len() {
                keys.truncate(ndx) // Throws
            }
        });
        (ndx..len).rev().for_each(|i| self.remove_payload(i, false)); // Throws
        self.words_mut().truncate(ndx) // Throws
    }

    /// The first element of `range` that is equal to `value`.
    ///
    /// # Safety
    /// The data of a text or a binary must be readable.
    pub(crate) unsafe fn find(&self, value: &Mixed, mut range: Range<usize>) -> Option<usize> {
        if value.is_null() {
            return self.words.find(Word::NULL.0, range);
        }
        range.find(|&ndx| {
            data_types_are_comparable(self.word(ndx).data_type(), value.data_type())
                // SAFETY: same contract. The data of an element is in the leaf.
                && unsafe { compare(&self.get(ndx), value) == 0 }
        })
    }

    // --- The keys of nested collections ------------------------------------------------------------------

    /// The keys, if there are any. There can be fewer than elements.
    fn keys(&self) -> Option<Array> {
        if self.root.len() <= KEYS || self.root.get(KEYS) == 0 {
            return None;
        }
        let mut keys = self.root.sibling();
        attach(&mut keys, &self.root, KEYS);
        Some(keys)
    }

    fn change_keys(&mut self, change: impl FnOnce(&mut Array)) {
        if let Some(mut keys) = self.keys() {
            change(&mut Child::new(&mut keys, &mut self.root, KEYS)) // Throws
        }
    }

    /// Makes keys if there are none, which are all 0. Returns whether there were.
    pub(crate) fn ensure_keys(&mut self) -> bool {
        self.make_slot(KEYS); // Throws
        if self.root.get(KEYS) != 0 {
            return true;
        }
        let mut keys = self.root.sibling();
        keys.create(NORMAL, false, self.words.len(), 0); // Throws
        self.root.set(KEYS, keys.node_ref() as i64); // Throws
        false
    }

    /// The element with this key.
    pub(crate) fn find_key(&self, key: i64) -> Option<usize> {
        let keys = self.keys()?;
        keys.find(key, 0..keys.len())
    }

    /// The key of the element, or 0 if it has none.
    pub(crate) fn key(&self, ndx: usize) -> i64 {
        self.keys().filter(|keys| ndx < keys.len()).map_or(0, |keys| keys.get(ndx))
    }

    pub(crate) fn set_key(&mut self, ndx: usize, key: i64) {
        if self.root.get(KEYS) == 0 {
            let mut keys = self.root.sibling();
            keys.create(NORMAL, false, 0, 0); // Throws
            self.root.set(KEYS, keys.node_ref() as i64); // Throws
        }
        self.change_keys(|keys| {
            while keys.len() <= ndx {
                keys.push(0) // Throws
            }
            keys.set(ndx, key) // Throws
        })
    }

    // --- Removing from the slots -------------------------------------------------------------------------

    /// Makes the element that is at `old_ndx` of a slot refer to `new_ndx`.
    fn replace_index(&mut self, slot: usize, old_ndx: usize, new_ndx: usize) {
        let is_match = |&ndx: &usize| self.word(ndx).slot() == slot && self.word(ndx).index() == old_ndx;
        if let Some(ndx) = (0..self.len()).find(is_match) {
            let word = self.word(ndx).with_index(new_ndx);
            self.words_mut().set(ndx, word.0) // Throws
        }
    }

    /// Removes what the element has in a slot, but not the element. A nested collection is freed if `frees_collection` is set.
    fn remove_payload(&mut self, ndx: usize, frees_collection: bool) {
        let word = self.word(ndx);
        let (slot, ndx) = (word.slot(), word.index());
        let last_ndx = match slot {
            INTS => self.ints_mut().len(), // Throws
            PAIRS => self.pairs_mut().len() / 2, // Throws
            TEXTS => self.texts_mut().len(), // Throws
            REFS => self.refs_mut().len(), // Throws
            _ => return,
        } - 1;
        let old_collection = if slot == REFS { self.refs_mut().disown(ndx) } else { None };
        // The last one takes the place.
        let moves = ndx != last_ndx;
        if moves {
            match slot {
                INTS => {
                    let mut ints = self.ints_mut();
                    let last = ints.get(last_ndx);
                    ints.set(ndx, last) // Throws
                }
                PAIRS => {
                    let mut pairs = self.pairs_mut();
                    for i in [0, 1] {
                        let last = pairs.get(2 * last_ndx + i);
                        pairs.set(2 * ndx + i, last) // Throws
                    }
                }
                TEXTS => {
                    // This is never null here, also if it is empty.
                    let last = self.text(last_ndx).unwrap_or_default().to_vec();
                    self.texts_mut().set(ndx, Some(&last)) // Throws
                }
                _ => {
                    let mut refs = self.refs_mut();
                    let last = refs.get(last_ndx);
                    refs.set(ndx, last) // Throws
                }
            }
            self.replace_index(slot, last_ndx, ndx); // Throws
        }
        match slot {
            INTS => self.ints_mut().remove(last_ndx), // Throws
            PAIRS => self.pairs_mut().truncate(2 * last_ndx), // Throws
            TEXTS => self.texts_mut().remove(last_ndx), // Throws
            _ => {
                self.refs_mut().remove(last_ndx); // Throws
                if !frees_collection {
                    old_collection.map(OwnedNode::release);
                }
            }
        }
    }
}

// SAFETY: the node has the refs of the slots, which are attached when they are used.
unsafe impl Accessor for MixedValues {
    fn root(&self) -> &Array {
        &self.root
    }
    fn root_mut(&mut self) -> &mut Array {
        &mut self.root
    }
    unsafe fn init_from_ref(&mut self, r#ref: usize) {
        // SAFETY: same contract.
        unsafe { self.root.init_from_ref(r#ref) };
        attach(&mut self.words, &self.root, WORDS);
        self.ints = OnceCell::new();
        self.pairs = OnceCell::new();
        self.texts = OnceCell::new();
        self.refs = OnceCell::new();
    }
}
