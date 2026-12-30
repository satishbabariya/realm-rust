//! Port of `upstream/src/realm/array_mixed.cpp`.
//!
//! `ArrayMixed` is the leaf for Mixed columns, Mixed lists and dictionary
//! values. It is a `type_HasRefs` array with up to six slots:
//!
//! | slot | array | holds |
//! |---|---|---|
//! | 0 | `m_composite` | one packed word per element |
//! | 1 | `m_ints` | big ints, float/double bits, ObjKeys |
//! | 2 | `m_int_pairs` | timestamps, Decimal128, typed links (two words each) |
//! | 3 | `m_strings` (ArrayString) | strings, binaries, ObjectId and UUID bytes |
//! | 4 | `m_refs` | nested collection refs (created on demand) |
//! | 5 | keys | nested collection keys (created on demand) |
//!
//! Each composite word is `value << 8 | payload_idx << 5 | (data_type + 1)`.
//! `value` is the inline value itself, for ints that fit in 32 bits and for
//! bools, or else an index into a payload array. Payload arrays are kept dense:
//! erasing an element moves the payload array's last entry into the hole and
//! rewrites the one composite word that pointed at it (`replace_index`). That
//! move order is on disk, so it is mirrored exactly.
//!
//! ## Object layout (measured, see abi/layout.rs)
//!
//! `class ArrayMixed : public ArrayPayload, private Array` — 1080 bytes:
//! payload vptr at 0, `Array` at 8, then `m_composite`, `m_ints`,
//! `m_int_pairs` (Array), `m_strings` (ArrayString, 512 bytes) and `m_refs`
//! (ArrayRef). The vtable, typeinfo and inline virtuals are emitted by other
//! objects too (no key function here), so only the 26 out-of-line members are
//! sole definitions.
//!
//! ## ABI
//!
//! `Mixed` is 24 bytes and trivially copyable. By value it is passed in memory
//! (on the stack), and it is returned through sret.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::array::{
    construct_array_at, destroy_deep_ref, destroy_ref, stack_array, ArrayPtr, MemRef,
};
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_string as strings;
use crate::mixed::{compare, data_types_are_comparable};
pub use crate::types::{Mixed, StringData};

const ARRAY_BASE: usize = L::ArrayMixed_ARRAY_BASE;
const _: () = assert!(ARRAY_BASE == 8);
const _: () = assert!(L::ArrayMixed_SIZE == 1080);

const NPOS: usize = usize::MAX;

// payload indices
const PAYLOAD_IDX_TYPE: usize = 0;
const PAYLOAD_IDX_INT: usize = 1;
const PAYLOAD_IDX_PAIR: usize = 2;
const PAYLOAD_IDX_STR: usize = 3;
const PAYLOAD_IDX_REF: usize = 4;
const PAYLOAD_IDX_KEY: usize = 5;
const PAYLOAD_IDX_SIZE: usize = 6;

// DataType values (data_type.hpp)
const TYPE_INT: i32 = 0;
const TYPE_BOOL: i32 = 1;
const TYPE_STRING: i32 = 2;
const TYPE_BINARY: i32 = 4;
const TYPE_TIMESTAMP: i32 = 8;
const TYPE_FLOAT: i32 = 9;
const TYPE_DOUBLE: i32 = 10;
const TYPE_DECIMAL: i32 = 11;
const TYPE_LINK: i32 = 12;
const TYPE_OBJECT_ID: i32 = 15;
const TYPE_TYPED_LINK: i32 = 16;
const TYPE_UUID: i32 = 17;

const TYPE_NORMAL: i32 = L::NodeHeader_type_Normal;
const TYPE_HAS_REFS: i32 = L::NodeHeader_type_HasRefs;

/// The null values that a payload array can hold for these types.
const NULL_FLOAT: u32 = 0x7fc0_00aa;
const NULL_DOUBLE: u64 = 0x7ff8_0000_0000_00aa;
const NULL_OBJ_KEY: i64 = -1;
const NULL_TABLE_KEY: u32 = u32::MAX >> 1;

/// An element of `m_composite`, laid out as the module docs describe. 0 is null.
#[derive(Clone, Copy, PartialEq)]
struct Word(i64);

impl Word {
    const NULL: Word = Word(0);
    const TYPE_MASK: i64 = 0b0001_1111;
    const PAYLOAD_SHIFT: u32 = 5;
    const VALUE_SHIFT: u32 = 8;

    /// A word that holds the value itself.
    fn inline(data_type: i32, value: i64) -> Word {
        Word((value << Self::VALUE_SHIFT).wrapping_add(i64::from(data_type) + 1))
    }

    /// A word that refers to element `ndx` of payload array `payload`.
    fn indexed(data_type: i32, payload: usize, ndx: usize) -> Word {
        Word(Word::inline(data_type, ndx as i64).0 | (payload as i64) << Self::PAYLOAD_SHIFT)
    }

    /// The same word with another index.
    fn with_index(self, ndx: usize) -> Word {
        Word((ndx << Self::VALUE_SHIFT) as i64 | (self.0 & 0xff))
    }

    /// -1 for null.
    fn data_type(self) -> i32 {
        ((self.0 & Self::TYPE_MASK) - 1) as i32
    }

    /// The payload array it refers to, or 0 if it holds the value itself.
    fn payload(self) -> usize {
        ((self.0 >> Self::PAYLOAD_SHIFT) & 0b111) as usize
    }

    fn value(self) -> i64 {
        self.0 >> Self::VALUE_SHIFT
    }

    fn index(self) -> usize {
        self.value() as usize
    }
}

impl Mixed {
    /// A value whose bytes are `bytes`, at most 16.
    fn from_bytes(data_type: i32, bytes: &[u8]) -> Self {
        let mut payload = [0; 16];
        payload[..bytes.len()].copy_from_slice(bytes);
        let v = u128::from_le_bytes(payload);
        Mixed::new(data_type, [v as u64, (v >> 64) as u64])
    }

    /// `DataType get_type() const` → `DataType(m_type - 1)`
    #[inline]
    fn get_type(&self) -> i32 {
        self.m_type.wrapping_sub(1) as i32
    }
}

fn string_of(bytes: &[u8]) -> StringData {
    StringData { data: bytes.as_ptr(), size: bytes.len() }
}

extern "C" {
}

/// A C++ `ArrayMixed`.
///
/// It is **constructed** once its constructor has run, and **attached** when its
/// base array and `m_composite` are attached too. The payload arrays are attached on
/// first use, by the `ensure` methods. A change also needs a valid or null parent.
#[derive(Clone, Copy)]
struct Leaf(*mut u8);

impl Leaf {
    fn new(this: *const u8) -> Self {
        Leaf(this.cast_mut())
    }

    fn member(self, offset: usize) -> ArrayPtr {
        ArrayPtr(self.0.wrapping_add(offset))
    }

    fn base(self) -> ArrayPtr {
        self.member(ARRAY_BASE)
    }

    fn composite(self) -> ArrayPtr {
        self.member(L::ArrayMixed_m_composite)
    }

    fn ints(self) -> ArrayPtr {
        self.member(L::ArrayMixed_m_ints)
    }

    fn int_pairs(self) -> ArrayPtr {
        self.member(L::ArrayMixed_m_int_pairs)
    }

    fn refs(self) -> ArrayPtr {
        self.member(L::ArrayMixed_m_refs)
    }

    /// The `ArrayString`.
    fn strings(self) -> *mut u8 {
        self.0.wrapping_add(L::ArrayMixed_m_strings)
    }

    /// `this` as the `ArrayParent*` of the payload arrays.
    fn as_parent(self) -> *mut u8 {
        self.base().0.wrapping_add(L::Array_ARRAYPARENT_BASE)
    }

    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    unsafe fn word(self, ndx: usize) -> Word {
        // SAFETY: same contract.
        Word(unsafe { self.composite().get(ndx) })
    }

    /// Call `f` with the keys, if there are any.
    ///
    /// # Safety
    /// Needs an attached leaf.
    unsafe fn with_keys(self, f: impl FnOnce(ArrayPtr)) {
        let base = self.base();
        // SAFETY: the ref is that of an array. The local array stays in place while
        // its handle is used.
        unsafe {
            if base.size() <= PAYLOAD_IDX_KEY {
                return;
            }
            let r#ref = base.get_as_ref(PAYLOAD_IDX_KEY);
            if r#ref != 0 {
                let mut storage = stack_array(base.alloc_ptr());
                let keys = storage.ptr();
                keys.set_parent(self.as_parent(), PAYLOAD_IDX_KEY);
                keys.init_from_ref(r#ref);
                f(keys);
            }
        }
    }

    /// Element `ndx`. A string or binary points into the leaf.
    ///
    /// # Safety
    /// Needs an attached leaf with more than `ndx` elements.
    unsafe fn get(self, ndx: usize) -> Mixed {
        // SAFETY: a word that is not null refers to an element of the payload array
        // for its type, or to two elements of `m_int_pairs`. ObjectIds and UUIDs are
        // stored as strings of their size.
        unsafe {
            let word = self.word(ndx);
            if word == Word::NULL {
                return Mixed::NULL;
            }
            let ty = word.data_type();
            let int = || {
                ensure_int_array(self.0);
                self.ints().get(word.index())
            };
            let pair = || {
                ensure_int_pair_array(self.0);
                let first = word.index() << 1;
                (self.int_pairs().get(first), self.int_pairs().get(first + 1))
            };
            let string = || {
                ensure_string_array(self.0);
                strings::get(self.strings(), word.index())
            };
            // As in C++, a payload that is the null value of its type is a null.
            match ty {
                TYPE_INT if word.payload() != 0 => Mixed::new(ty, [int() as u64, 0]),
                TYPE_INT => Mixed::new(ty, [word.value() as u64, 0]),
                TYPE_BOOL => Mixed::new(ty, [u64::from(word.value() != 0), 0]),
                TYPE_FLOAT => match int() as u32 {
                    NULL_FLOAT => Mixed::NULL,
                    bits => Mixed::new(ty, [u64::from(bits), 0]),
                },
                TYPE_DOUBLE => match int() as u64 {
                    NULL_DOUBLE => Mixed::NULL,
                    bits => Mixed::new(ty, [bits, 0]),
                },
                TYPE_LINK => match int() {
                    NULL_OBJ_KEY => Mixed::NULL,
                    key => Mixed::new(ty, [key as u64, 0]),
                },
                TYPE_STRING | TYPE_BINARY => {
                    let s = string();
                    if s.is_null() {
                        return Mixed::NULL;
                    }
                    Mixed::new(ty, [s.data as u64, s.size as u64])
                }
                TYPE_OBJECT_ID => Mixed::from_bytes(ty, &string().as_bytes().unwrap_or_default()[..L::ObjectId_SIZE]),
                TYPE_UUID => Mixed::from_bytes(ty, &string().as_bytes().unwrap_or_default()[..L::UUID_SIZE]),
                TYPE_TIMESTAMP => {
                    let (seconds, nanoseconds) = pair();
                    // The null flag, after the nanoseconds, is false.
                    Mixed::new(ty, [seconds as u64, u64::from(nanoseconds as u32)])
                }
                TYPE_DECIMAL => {
                    let (low, high) = pair();
                    let value = Decimal128 { w: [low as u64, high as u64] };
                    if value.is_null() {
                        return Mixed::NULL;
                    }
                    Mixed::new(ty, value.w)
                }
                TYPE_TYPED_LINK => {
                    let (table_key, obj_key) = pair();
                    let table_key = table_key as u32;
                    if table_key == NULL_TABLE_KEY || obj_key == NULL_OBJ_KEY {
                        return Mixed::NULL;
                    }
                    Mixed::new(ty, [obj_key as u64, u64::from(table_key)])
                }
                _ if word.payload() == PAYLOAD_IDX_REF => {
                    ensure_ref_array(self.0);
                    Mixed::new(ty, [self.refs().get(word.index()) as u64, 0])
                }
                _ => Mixed::NULL,
            }
        }
    }

    /// The word for `value`, whose payload is added to the leaf if it has one.
    ///
    /// # Safety
    /// Needs an attached leaf. A string or binary in `value` must be readable and not
    /// in this leaf.
    unsafe fn store(self, value: &Mixed) -> Word {
        let ty = value.get_type();
        // SAFETY: the `ensure` functions attach the array that is then added to.
        unsafe {
            let int = |v: i64| {
                ensure_int_array(self.0); // Throws
                let ndx = self.ints().size();
                self.ints().add(v); // Throws
                Word::indexed(ty, PAYLOAD_IDX_INT, ndx)
            };
            let pair = |first: i64, second: i64| {
                ensure_int_pair_array(self.0); // Throws
                let ndx = self.int_pairs().size() / 2;
                self.int_pairs().add(first); // Throws
                self.int_pairs().add(second); // Throws
                Word::indexed(ty, PAYLOAD_IDX_PAIR, ndx)
            };
            let string = |v: StringData| {
                ensure_string_array(self.0); // Throws
                let ndx = strings::size(self.strings());
                strings::add(self.strings(), v); // Throws
                Word::indexed(ty, PAYLOAD_IDX_STR, ndx)
            };
            let [low, high] = value.w;
            match ty {
                TYPE_INT if i32::try_from(value.int_val()).is_ok() => Word::inline(ty, value.int_val()),
                TYPE_INT | TYPE_DOUBLE | TYPE_LINK => int(value.int_val()),
                TYPE_BOOL => Word::inline(ty, i64::from(low as u8 != 0)),
                TYPE_FLOAT => int(i64::from(low as u32)),
                TYPE_STRING | TYPE_BINARY => string(value.get_string()),
                TYPE_OBJECT_ID => string(string_of(&value.payload_bytes()[..L::ObjectId_SIZE])),
                TYPE_UUID => string(string_of(&value.payload_bytes()[..L::UUID_SIZE])),
                TYPE_TIMESTAMP => pair(low as i64, i64::from(high as i32)),
                TYPE_DECIMAL => pair(low as i64, high as i64),
                // An ObjLink has its object key first, but the leaf its table key.
                TYPE_TYPED_LINK => pair(i64::from(high as u32), low as i64),
                _ => {
                    // type_List or type_Dictionary
                    ensure_ref_array(self.0); // Throws
                    let ndx = self.refs().size();
                    self.refs().add(value.int_val()); // Throws
                    Word::indexed(ty, PAYLOAD_IDX_REF, ndx)
                }
            }
        }
    }

    /// Remove element `ndx` of `array`, the payload array `payload`, by moving the
    /// last one there.
    ///
    /// # Safety
    /// Needs an attached leaf and an attached `array` with more than `ndx` elements.
    unsafe fn swap_remove(self, array: ArrayPtr, payload: usize, ndx: usize) {
        // SAFETY: same contract.
        unsafe {
            let last_ndx = array.size() - 1;
            if ndx != last_ndx {
                array.set(ndx, array.get(last_ndx)); // Throws
                replace_index(self.0, last_ndx, ndx, payload); // Throws
            }
            array.erase(last_ndx); // Throws
        }
    }
}

// ---------------------------------------------------------------------------
// Exported members
// ---------------------------------------------------------------------------

/// `ArrayMixed::ArrayMixed(Allocator&)`. Fields the C++
/// leaves indeterminate (`m_ref`, bounds, ...) are zero here.
///
/// # Safety
/// `this` must be writable for `ArrayMixed_SIZE` bytes and aligned to 8. `alloc` must
/// be a valid allocator that outlives it.
pub unsafe extern "C-unwind" fn ctor_base(this: *mut u8, alloc: *const u8) {
    let leaf = Leaf::new(this);
    // SAFETY: the members are inside the object.
    unsafe {
        this.write_bytes(0, L::ArrayMixed_SIZE);
        for array in [leaf.base(), leaf.composite(), leaf.ints(), leaf.int_pairs(), leaf.refs()] {
            construct_array_at(array.0, alloc);
        }
        strings::ctor_c1(leaf.strings(), alloc);
        leaf.composite().set_parent(leaf.as_parent(), PAYLOAD_IDX_TYPE);
    }
}

/// # Safety
/// As for [`ctor_base`].
pub unsafe extern "C-unwind" fn ctor_complete(this: *mut u8, alloc: *const u8) {
    // SAFETY: same contract.
    unsafe { ctor_base(this, alloc) }
}

/// # Safety
/// `this` must be a constructed `ArrayMixed`.
pub unsafe extern "C-unwind" fn create(this: *mut u8) {
    let leaf = Leaf::new(this);
    // SAFETY: the base array is attached before the first element is set.
    unsafe {
        leaf.base().create_sized(TYPE_HAS_REFS, false, PAYLOAD_IDX_SIZE, 0); // Throws
        leaf.composite().create_sized(TYPE_NORMAL, false, 0, 0); // Throws
        leaf.composite().update_parent(); // Throws
    }
}

/// # Safety
/// `this` must be a constructed `ArrayMixed`, and `mem` a mixed leaf in its allocator.
pub unsafe extern "C" fn init_from_mem(this: *mut u8, mem: MemRef) {
    let leaf = Leaf::new(this);
    // SAFETY: same contract. The payload arrays are attached again on first use.
    unsafe {
        leaf.base().init_from_mem(mem);
        leaf.composite().init_from_parent();
        leaf.ints().detach();
        leaf.int_pairs().detach();
        strings::detach(leaf.strings());
        leaf.refs().detach();
    }
}

/// # Safety
/// `this` must be an attached `ArrayMixed`. A string or binary in `value` must be
/// readable and not in this leaf.
pub unsafe extern "C-unwind" fn add(this: *mut u8, value: Mixed) {
    let leaf = Leaf::new(this);
    // SAFETY: same contract.
    unsafe {
        let word = if value.is_null() { Word::NULL } else { leaf.store(&value) }; // Throws
        leaf.composite().add(word.0); // Throws
    }
}

/// # Safety
/// As for [`add`], and the leaf must have more than `ndx` elements.
pub unsafe extern "C-unwind" fn set(this: *mut u8, ndx: usize, value: Mixed) {
    let leaf = Leaf::new(this);
    // SAFETY: same contract.
    unsafe {
        // Overwriting a collection with a value of another type destroys the
        // collection and its key.
        let destroy_collection = !value.is_type(leaf.word(ndx).data_type());

        if value.is_null() {
            set_null(this, ndx); // Throws
        } else {
            erase_linked_payload(this, ndx, destroy_collection.into()); // Throws
            let word = leaf.store(&value); // Throws
            leaf.composite().set(ndx, word.0); // Throws
        }

        if destroy_collection {
            leaf.with_keys(|keys| {
                if ndx < keys.size() {
                    keys.set(ndx, 0); // Throws
                }
            });
        }
    }
}

/// # Safety
/// As for [`add`], and the leaf must have at least `ndx` elements.
pub unsafe extern "C-unwind" fn insert(this: *mut u8, ndx: usize, value: Mixed) {
    let leaf = Leaf::new(this);
    // SAFETY: same contract. The keys are read and changed only where there are any.
    unsafe {
        let word = if value.is_null() { Word::NULL } else { leaf.store(&value) }; // Throws
        leaf.composite().insert(ndx, word.0); // Throws
        leaf.with_keys(|keys| {
            // There can be fewer keys than elements (see `set_key`). C++ makes the array one longer then too, but writes
            // the 0 outside of it, and the last key has what was in the memory before.
            keys.insert(ndx.min(keys.size()), 0); // Throws
        });
    }
}

/// # Safety
/// `this` must be an attached `ArrayMixed` with more than `ndx` elements.
pub unsafe extern "C-unwind" fn set_null(this: *mut u8, ndx: usize) {
    let leaf = Leaf::new(this);
    // SAFETY: same contract.
    unsafe {
        if leaf.word(ndx) != Word::NULL {
            erase_linked_payload(this, ndx, 1); // Throws
            leaf.composite().set(ndx, 0); // Throws
        }
    }
}

/// `Mixed ArrayMixed::get(size_t) const`: returns through sret.
///
/// # Safety
/// As for [`set_null`], and `ret` must be writable.
pub unsafe extern "C-unwind" fn get(ret: *mut Mixed, this: *const u8, ndx: usize) -> *mut Mixed {
    // SAFETY: same contract.
    unsafe { ret.write(Leaf::new(this).get(ndx)) };
    ret
}

/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe extern "C-unwind" fn clear(this: *mut u8) {
    let leaf = Leaf::new(this);
    let base = leaf.base();
    // SAFETY: only this leaf refers to the arrays that are destroyed. As in C++, a
    // payload array that is not attached is left alone.
    unsafe {
        leaf.composite().truncate(0); // Throws
        leaf.ints().destroy();
        leaf.int_pairs().destroy();
        strings::destroy(leaf.strings());
        leaf.refs().destroy_deep();
        base.set(PAYLOAD_IDX_INT, 0); // Throws
        base.set(PAYLOAD_IDX_PAIR, 0); // Throws
        base.set(PAYLOAD_IDX_STR, 0); // Throws
        if base.size() > PAYLOAD_IDX_REF {
            base.set(PAYLOAD_IDX_REF, 0); // Throws
        }
        if base.size() > PAYLOAD_IDX_KEY {
            let r#ref = base.get_as_ref(PAYLOAD_IDX_KEY);
            if r#ref != 0 {
                destroy_ref(r#ref, base.alloc_ptr());
                base.set(PAYLOAD_IDX_KEY, 0); // Throws
            }
        }
    }
}

/// # Safety
/// As for [`set_null`].
pub unsafe extern "C-unwind" fn erase(this: *mut u8, ndx: usize) {
    let leaf = Leaf::new(this);
    // SAFETY: same contract. The keys are read and changed only where there are any.
    unsafe {
        erase_linked_payload(this, ndx, 1); // Throws
        leaf.composite().erase(ndx); // Throws
        leaf.with_keys(|keys| {
            // As in `insert`: an element without a key has nothing to erase.
            if ndx < keys.size() {
                keys.erase(ndx); // Throws
            }
        });
    }
}

/// # Safety
/// `this` and `dst` must be attached and different `ArrayMixed`s, and `this` must have
/// at least `ndx` elements.
pub unsafe extern "C-unwind" fn move_(this: *mut u8, dst: *mut u8, ndx: usize) {
    let leaf = Leaf::new(this);
    // SAFETY: the elements are copied before they are removed. Nested collections now
    // belong to `dst`, so they are not freed.
    unsafe {
        let size = leaf.composite().size();
        let original_dst_size = Leaf::new(dst).composite().size();
        for i in ndx..size {
            add(dst, leaf.get(i)); // Throws
        }
        leaf.with_keys(|keys| {
            ensure_keys(dst); // Throws
            // An element without a key has the key 0.
            let has_keys = keys.size();
            for (to, from) in (original_dst_size..).zip(ndx..size) {
                set_key(dst, to, if from < has_keys { keys.get(from) } else { 0 }); // Throws
            }
            // This copies the node if it is from another version, also if nothing is erased.
            if ndx <= has_keys {
                keys.truncate(ndx); // Throws
            }
        });
        for i in (ndx..size).rev() {
            erase_linked_payload(this, i, 0); // Throws
        }
        leaf.composite().truncate(ndx); // Throws
    }
}

/// # Safety
/// `this` must be an attached `ArrayMixed`. `end` must be `NPOS` or at most its size.
/// A string or binary in `value` must be readable.
pub unsafe extern "C-unwind" fn find_first(this: *const u8, value: Mixed, begin: usize, end: usize) -> usize {
    let leaf = Leaf::new(this);
    // SAFETY: same contract.
    unsafe {
        if value.is_null() {
            return leaf.composite().find_first(Word::NULL.0, begin, end);
        }
        let end = if end == NPOS { leaf.composite().size() } else { end };
        let is_match = |&i: &usize| {
            data_types_are_comparable(leaf.word(i).data_type(), value.get_type())
                && compare(&leaf.get(i), &value) == 0
        };
        (begin..end).find(is_match).unwrap_or(NPOS)
    }
}

/// Create the keys if there are none. Returns whether there were.
///
/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe extern "C-unwind" fn ensure_keys(this: *mut u8) -> bool {
    let leaf = Leaf::new(this);
    let base = leaf.base();
    // SAFETY: same contract. The local array stays in place while its handle is used.
    unsafe {
        if base.size() > PAYLOAD_IDX_KEY && base.get(PAYLOAD_IDX_KEY) != 0 {
            return true;
        }
        let mut storage = stack_array(base.alloc_ptr());
        let keys = storage.ptr();
        keys.set_parent(leaf.as_parent(), PAYLOAD_IDX_KEY);
        keys.create_sized(TYPE_NORMAL, false, leaf.composite().size(), 0); // Throws
        keys.update_parent(); // Throws
        false
    }
}

/// # Safety
/// `this` must be an attached `ArrayMixed` with room for keys.
pub unsafe extern "C" fn find_key(this: *const u8, key: i64) -> usize {
    let mut found = NPOS; // realm::not_found
    // SAFETY: same contract.
    unsafe { Leaf::new(this).with_keys(|keys| found = keys.find_first(key, 0, NPOS)) };
    found
}

/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe extern "C-unwind" fn set_key(this: *mut u8, ndx: usize, key: i64) {
    // SAFETY: same contract. The local array stays in place while its handle is used.
    unsafe {
        let mut storage = stack_array(Leaf::new(this).base().alloc_ptr());
        let keys = storage.ptr();
        ensure_array_accessor(this, keys.0, PAYLOAD_IDX_KEY); // Throws
        while keys.size() <= ndx {
            keys.add(0); // Throws
        }
        keys.set(ndx, key); // Throws
    }
}

/// The key of element `ndx`, or 0 if it has none.
///
/// # Safety
/// `this` must be an attached `ArrayMixed` with room for keys.
pub unsafe extern "C" fn get_key(this: *const u8, ndx: usize) -> i64 {
    let mut key = 0;
    // SAFETY: same contract.
    unsafe {
        Leaf::new(this).with_keys(|keys| {
            if ndx < keys.size() {
                key = keys.get(ndx);
            }
        });
    }
    key
}

/// Attach `arr` to slot `ndx_in_parent`, with a new array if the slot is empty.
///
/// # Safety
/// `this` must be an attached `ArrayMixed` with that slot. `arr` must be a constructed
/// array with the same allocator.
pub unsafe fn ensure_array_accessor(this: *const u8, arr: *mut u8, ndx_in_parent: usize) {
    let leaf = Leaf::new(this);
    let array = ArrayPtr(arr);
    // SAFETY: same contract.
    unsafe {
        if array.is_attached() {
            return;
        }
        let r#ref = leaf.base().get_as_ref(ndx_in_parent);
        array.set_parent(leaf.as_parent(), ndx_in_parent);
        if r#ref != 0 {
            array.init_from_ref(r#ref);
        } else {
            let r#type = if ndx_in_parent == PAYLOAD_IDX_REF { TYPE_HAS_REFS } else { TYPE_NORMAL };
            array.create_sized(r#type, false, 0, 0); // Throws
            array.update_parent(); // Throws
        }
    }
}

/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe fn ensure_int_array(this: *const u8) {
    // SAFETY: same contract.
    unsafe { ensure_array_accessor(this, Leaf::new(this).ints().0, PAYLOAD_IDX_INT) } // Throws
}

/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe fn ensure_int_pair_array(this: *const u8) {
    // SAFETY: same contract.
    unsafe { ensure_array_accessor(this, Leaf::new(this).int_pairs().0, PAYLOAD_IDX_PAIR) } // Throws
}

/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe fn ensure_string_array(this: *const u8) {
    let leaf = Leaf::new(this);
    // SAFETY: `m_arr` always points to the array of a constructed `ArrayString`.
    // `create` can change it, so it is read again.
    unsafe {
        let array = || ArrayPtr(*leaf.strings().add(L::ArrayString_m_arr).cast::<*mut u8>());
        if array().is_attached() {
            return;
        }
        let r#ref = leaf.base().get_as_ref(PAYLOAD_IDX_STR);
        array().set_parent(leaf.as_parent(), PAYLOAD_IDX_STR);
        if r#ref != 0 {
            strings::init_from_ref(leaf.strings(), r#ref);
        } else {
            strings::create(leaf.strings()); // Throws
            array().update_parent(); // Throws
        }
    }
}

/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe fn ensure_ref_array(this: *const u8) {
    let leaf = Leaf::new(this);
    // SAFETY: same contract. Old files have leaves without this slot.
    unsafe {
        while leaf.base().size() <= PAYLOAD_IDX_REF {
            leaf.base().add(0); // Throws
        }
        ensure_array_accessor(this, leaf.refs().0, PAYLOAD_IDX_REF); // Throws
    }
}

/// Make the element that refers to `old_ndx` of a payload array refer to `new_ndx`.
///
/// # Safety
/// `this` must be an attached `ArrayMixed`.
pub unsafe fn replace_index(
    this: *mut u8,
    old_ndx: usize,
    new_ndx: usize,
    payload_arr_index: usize,
) {
    if old_ndx == new_ndx {
        return;
    }
    let leaf = Leaf::new(this);
    // SAFETY: same contract.
    unsafe {
        for i in 0..leaf.composite().size() {
            let word = leaf.word(i);
            if word.payload() == payload_arr_index && word.index() == old_ndx {
                leaf.composite().set(i, word.with_index(new_ndx).0); // Throws
                return;
            }
        }
    }
}

/// Remove the payload of element `ndx`, but not the element. A nested collection is
/// freed only if `free_linked_arrays` is set.
///
/// # Safety
/// As for [`set_null`].
pub unsafe fn erase_linked_payload(this: *mut u8, ndx: usize, free_linked_arrays: u32) {
    // GCC leaves the upper bits of narrow argument registers undefined.
    let free_linked_arrays: bool = free_linked_arrays as u8 != 0;
    let leaf = Leaf::new(this);
    // SAFETY: a word with a payload refers to an element of that array, and no other
    // word refers to it.
    unsafe {
        let word = leaf.word(ndx);
        let (payload, erase_ndx) = (word.payload(), word.index());
        // Clean up current value by moving last over
        match payload {
            PAYLOAD_IDX_INT => {
                ensure_int_array(this); // Throws
                leaf.swap_remove(leaf.ints(), payload, erase_ndx); // Throws
            }
            PAYLOAD_IDX_STR => {
                ensure_string_array(this); // Throws
                let last_ndx = strings::size(leaf.strings()) - 1;
                if erase_ndx != last_ndx {
                    // A copy, because `set` can move the node that the string is in.
                    // It is never null, even when empty.
                    let last = strings::get(leaf.strings(), last_ndx).as_bytes().unwrap_or_default().to_vec();
                    strings::set(leaf.strings(), erase_ndx, string_of(&last)); // Throws
                    replace_index(this, last_ndx, erase_ndx, payload); // Throws
                }
                strings::erase(leaf.strings(), last_ndx); // Throws
            }
            PAYLOAD_IDX_PAIR => {
                ensure_int_pair_array(this); // Throws
                let pairs = leaf.int_pairs();
                let last_ndx = pairs.size() / 2 - 1;
                if erase_ndx != last_ndx {
                    pairs.set(erase_ndx * 2, pairs.get(last_ndx * 2)); // Throws
                    pairs.set(erase_ndx * 2 + 1, pairs.get(last_ndx * 2 + 1)); // Throws
                    replace_index(this, last_ndx, erase_ndx, payload); // Throws
                }
                pairs.truncate(last_ndx * 2); // Throws
            }
            PAYLOAD_IDX_REF => {
                ensure_ref_array(this); // Throws
                let old_ref = leaf.refs().get(erase_ndx) as usize;
                leaf.swap_remove(leaf.refs(), payload, erase_ndx); // Throws
                if old_ref != 0 && free_linked_arrays {
                    destroy_deep_ref(old_ref, leaf.base().alloc_ptr());
                }
            }
            _ => {}
        }
    }
}
