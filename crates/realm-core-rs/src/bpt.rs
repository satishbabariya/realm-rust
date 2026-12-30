//! `BPlusTree<T>` for the eighteen element types that `Lst<T>` and `Set<T>`
//! store (list.cpp).
//!
//! The class template lives in bplustree.hpp; every member the header leaves
//! out of line, the `FunctionRef` trampolines of its lambdas, the
//! `LeafNode` overrides and the vtables were instantiated by whichever
//! translation unit came first in archive order. With list.o ported, the
//! crate is their only definer.
//!
//! Layout (all `T`): `BPlusTreeBase` (0x40 bytes), then the inline
//! `m_leaf_cache` `LeafNode` at 0x40. A `LeafNode` is the `BPlusTreeLeaf`
//! part (vptr, `m_tree`) and the `LeafArray` at +0x10; the tree's size is
//! `0x40 + sizeof(LeafNode)`, and heap leaves are `sizeof(LeafNode)` bytes.
//!
//! Each element type maps to the leaf array the cluster leaves already use
//! (`cluster::leaf::Kind`) for the operations that do not depend on the type of
//! the value; [`Bpt`] adds those that do, as the header-inline bodies of each
//! leaf class have them.
//!
//! [`Tree`] is the handle for a tree of known element type. The exported
//! functions take it and [`LeafNode`] in place of `this`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::cell::UnsafeCell;
use core::marker::PhantomData;

use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_fixed_bytes::{object_id, uuid, Opt};
use crate::bplustree::{
    base_d2, tree_size, IteratorControl, NodeFn, NodeRef, TreeRef,
};
use crate::cluster::leaf::{Kind, Leaf};
use crate::libstdcxx::LocalVec;
use crate::collection_parent::elem::*;
use crate::collection_parent::M;
use crate::cxx::{with_object};
use crate::db::LocalString;
use crate::types::{data_type, BinaryData};
use crate::{array_binary, array_decimal128, array_integer, array_mixed, array_string, array_timestamp, mixed};

mod mixed_keys;

/// How `BPlusTree<T>` stores an element type.
///
/// The functions for elements get a leaf of [`KIND`](Self::KIND) that is attached, and panic if it
/// does not have the index.
///
/// # Safety
/// The functions must keep to what the class for `KIND` allows.
pub(crate) unsafe trait Bpt: Elem + Sized {
    const KIND: Kind;
    /// `sizeof(BPlusTree<T>)`
    const TREE_SIZE: usize = tree_size(Self::KIND);

    fn get(leaf: Leaf<'_>, ndx: usize) -> Self::V;
    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable. It must not be in the
    /// leaf.
    unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Self::V);
    /// # Safety
    /// As for [`set`](Self::set).
    unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Self::V);
    /// The first element that is equal to `value`.
    ///
    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable.
    unsafe fn find_first(leaf: Leaf<'_>, value: Self::V) -> Option<usize>;
    /// `BPlusTree<T>::swap(ndx1, ndx2)`
    fn swap(tree: Tree<'_, Self>, ndx1: usize, ndx2: usize) {
        let value1 = tree.get(ndx1);
        let value2 = tree.get(ndx2);
        // SAFETY: only types whose values have no data use this.
        unsafe {
            tree.set(ndx1, value2); // Throws
            tree.set(ndx2, value1); // Throws
        }
    }
}

const _: () = {
    assert!(I64::TREE_SIZE == L::BPlusTreeInt_SIZE);
    assert!(StrE::TREE_SIZE == L::BPlusTreeString_SIZE);
    assert!(MixE::TREE_SIZE == L::BPlusTreeMixed_SIZE);
};

// ---------------------------------------------------------------------------
// The element types

/// Checks that `leaf` is of the class for `E` and has `ndx`, and returns its address.
fn at<E: Bpt>(leaf: Leaf<'_>, ndx: usize) -> *mut u8 {
    assert!(leaf.kind() == E::KIND && ndx < leaf.len());
    leaf.as_ptr()
}

/// As [`at`], for an index to insert at.
fn before<E: Bpt>(leaf: Leaf<'_>, ndx: usize) -> *mut u8 {
    assert!(leaf.kind() == E::KIND && ndx <= leaf.len());
    leaf.as_ptr()
}

/// The result of a function that returns `realm::not_found`.
fn found(ndx: usize) -> Option<usize> {
    (ndx != usize::MAX).then_some(ndx)
}

/// `$decode` and `$encode` convert between the value and the integer that is stored for it.
macro_rules! int_leaf {
    ($E:ident, $kind:ident, $decode:expr, $encode:expr) => {
        // SAFETY: this is the class of the leaf array.
        unsafe impl $crate::bpt::Bpt for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: Leaf<'_>, ndx: usize) -> Self::V {
                $decode(leaf.array().get(ndx))
            }
            unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                leaf.array().set(ndx, $encode(value)) // Throws
            }
            unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                leaf.array().insert(ndx, $encode(value)) // Throws
            }
            unsafe fn find_first(leaf: Leaf<'_>, value: Self::V) -> Option<usize> {
                leaf.array().find_first($encode(value), 0)
            }
        }
    };
}
pub(crate) use int_leaf;

/// `ArrayBool::null_value`
const BOOL_NULL: i64 = 3;

int_leaf!(I64, Int, |v| v, |v| v);
int_leaf!(Bool, Int, |v| v != 0, i64::from);
int_leaf!(
    OptBoolE,
    BoolNull,
    |v| OptBoolE::pack((v != BOOL_NULL).then_some(v != 0)),
    |v| OptBoolE::unpack(v).map_or(BOOL_NULL, i64::from)
);

// SAFETY: as for the integers above.
unsafe impl Bpt for OptI64E {
    const KIND: Kind = Kind::IntNull;
    fn get(leaf: Leaf<'_>, ndx: usize) -> OptI64 {
        at::<Self>(leaf, ndx);
        // SAFETY: the leaf has this element.
        Self::pack(unsafe { leaf.nullable_ints().get(ndx) })
    }
    unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: OptI64) {
        at::<Self>(leaf, ndx);
        // SAFETY: the leaf has this element.
        unsafe { leaf.nullable_ints().set(ndx, Self::unpack(value)) } // Throws
    }
    unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: OptI64) {
        before::<Self>(leaf, ndx);
        // SAFETY: the leaf has at least `ndx` elements.
        unsafe { leaf.nullable_ints().insert(ndx, Self::unpack(value)) } // Throws
    }
    unsafe fn find_first(leaf: Leaf<'_>, value: OptI64) -> Option<usize> {
        // SAFETY: this is the class of the leaf, which has a length and so is attached.
        found(unsafe { array_integer::find_first(before::<Self>(leaf, 0), value, 0, leaf.len()) })
    }
}

/// `BasicArray<T>` for `$E`, and `BasicArrayNull<T>` for `$Opt`. `$array` is the method for it.
macro_rules! basic_leaf {
    ($E:ident, $Opt:ident, $kind:ident, $array:ident) => {
        // SAFETY: this is the class of the leaf array.
        unsafe impl Bpt for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: Leaf<'_>, ndx: usize) -> Self::V {
                leaf.$array().get(ndx)
            }
            unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                leaf.$array().set(ndx, value) // Throws
            }
            unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                leaf.$array().insert(ndx, value) // Throws
            }
            unsafe fn find_first(leaf: Leaf<'_>, value: Self::V) -> Option<usize> {
                leaf.$array().find(value, 0, leaf.len())
            }
        }

        // SAFETY: as above. The two classes have the same layout.
        unsafe impl Bpt for $Opt {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: Leaf<'_>, ndx: usize) -> Self::V {
                Self::pack(leaf.$array().get_nullable(ndx))
            }
            unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                leaf.$array().set_nullable(ndx, Self::unpack(value)) // Throws
            }
            unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                leaf.$array().insert_nullable(ndx, Self::unpack(value)) // Throws
            }
            unsafe fn find_first(leaf: Leaf<'_>, value: Self::V) -> Option<usize> {
                leaf.$array().find_nullable(Self::unpack(value), 0, leaf.len())
            }
        }
    };
}
basic_leaf!(
    F32,
    OptF32E,
    Float,
    floats
);
basic_leaf!(
    F64,
    OptF64E,
    Double,
    doubles
);

// SAFETY: this is the class of the leaf array.
unsafe impl Bpt for TsE {
    const KIND: Kind = Kind::Timestamp;
    fn get(leaf: Leaf<'_>, ndx: usize) -> Ts {
        at::<Self>(leaf, ndx);
        let (seconds, nanoseconds) = leaf.timestamps();
        // SAFETY: both have an element for each of the leaf.
        unsafe {
            match seconds.get(ndx) {
                Some(seconds) => Ts { seconds, nanoseconds: nanoseconds.get(ndx) as i32, is_null: false },
                None => Ts { seconds: 0, nanoseconds: 0, is_null: true },
            }
        }
    }
    unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Ts) {
        // SAFETY: the leaf is of this class and has the element.
        unsafe { array_timestamp::set(at::<Self>(leaf, ndx), ndx, value) } // Throws
    }
    unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Ts) {
        // SAFETY: the leaf is of this class and has at least `ndx` elements.
        unsafe { array_timestamp::insert(before::<Self>(leaf, ndx), ndx, value) } // Throws
    }
    unsafe fn find_first(leaf: Leaf<'_>, value: Ts) -> Option<usize> {
        // SAFETY: the leaf is of this class.
        found(unsafe { array_timestamp::find_first_equal(before::<Self>(leaf, 0), value, 0, leaf.len()) })
    }
}

/// `ArrayFixedBytes<T>` for `$E`, and `ArrayFixedBytesNull<T>` for `$Opt`. `$T` holds the bytes.
macro_rules! fixed_leaf {
    ($E:ident, $Opt:ident, $kind:ident, $T:ident, $class:ident) => {
        // SAFETY: the classes have the same layout.
        unsafe impl Bpt for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: Leaf<'_>, ndx: usize) -> $T {
                // SAFETY: the leaf is of this class and has the element.
                $T(unsafe { $class::get(at::<Self>(leaf, ndx), ndx) }.bytes())
            }
            unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: $T) {
                // SAFETY: the leaf is of this class and has the element.
                unsafe { $class::set(at::<Self>(leaf, ndx), ndx, &value.0) } // Throws
            }
            unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: $T) {
                // SAFETY: the leaf is of this class and has at least `ndx` elements.
                unsafe { $class::insert(before::<Self>(leaf, ndx), ndx, &value.0) } // Throws
            }
            unsafe fn find_first(leaf: Leaf<'_>, value: $T) -> Option<usize> {
                // SAFETY: the leaf is of this class.
                found(unsafe { $class::find_first(before::<Self>(leaf, 0), &value.0, 0, leaf.len()) })
            }
        }

        // SAFETY: as above.
        unsafe impl Bpt for $Opt {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: Leaf<'_>, ndx: usize) -> Self::V {
                // SAFETY: the leaf is of this class and has the element.
                let is_null = unsafe { $class::is_null(at::<Self>(leaf, ndx), ndx) };
                Self::pack((!is_null).then(|| $E::get(leaf, ndx)))
            }
            unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                let value = Opt::from(Self::unpack(value).map(|value| value.0));
                // SAFETY: the leaf is of this class and has the element.
                unsafe { $class::null_set(at::<Self>(leaf, ndx), ndx, &value) } // Throws
            }
            unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Self::V) {
                let value = Opt::from(Self::unpack(value).map(|value| value.0));
                // SAFETY: the leaf is of this class and has at least `ndx` elements.
                unsafe { $class::null_insert(before::<Self>(leaf, ndx), ndx, &value) } // Throws
            }
            unsafe fn find_first(leaf: Leaf<'_>, value: Self::V) -> Option<usize> {
                let value = Opt::from(Self::unpack(value).map(|value| value.0));
                // SAFETY: the leaf is of this class.
                found(unsafe { $class::null_find_first(before::<Self>(leaf, 0), &value, 0, leaf.len()) })
            }
        }
    };
}
fixed_leaf!(
    OidE,
    OptOidE,
    ObjectIdNull,
    Oid,
    object_id
);
fixed_leaf!(
    UuidE,
    OptUuidE,
    UuidNull,
    Uuid,
    uuid
);

// SAFETY: this is the class of the leaf array.
unsafe impl Bpt for Dec {
    const KIND: Kind = Kind::Decimal;
    fn get(leaf: Leaf<'_>, ndx: usize) -> Decimal128 {
        // SAFETY: the leaf is of this class and has the element.
        unsafe { array_decimal128::get(at::<Self>(leaf, ndx), ndx) }
    }
    unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Decimal128) {
        // SAFETY: the leaf is of this class and has the element.
        unsafe { array_decimal128::set(at::<Self>(leaf, ndx), ndx, value) } // Throws
    }
    unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Decimal128) {
        // SAFETY: the leaf is of this class and has at least `ndx` elements.
        unsafe { array_decimal128::insert(before::<Self>(leaf, ndx), ndx, value) } // Throws
    }
    unsafe fn find_first(leaf: Leaf<'_>, value: Decimal128) -> Option<usize> {
        // SAFETY: the leaf is of this class.
        let ndx = unsafe { array_decimal128::find_first(before::<Self>(leaf, 0), value, 0, leaf.len()) };
        // The default value is found at 0 even if the leaf is empty.
        (ndx < leaf.len()).then_some(ndx)
    }
}

/// The two integers that an `ArrayTypedLink` stores for a link.
fn link_to_ints(link: Link) -> [i64; 2] {
    [(i64::from(link.table) + 1) & 0x7fff_ffff, link.key.wrapping_add(1)]
}

// SAFETY: this is the class of the leaf array.
unsafe impl Bpt for LinkE {
    const KIND: Kind = Kind::TypedLink;
    fn get(leaf: Leaf<'_>, ndx: usize) -> Link {
        let array = leaf.array();
        let table = array.get(2 * ndx).wrapping_sub(1) as u32 & 0x7fff_ffff;
        Link::new(array.get(2 * ndx + 1).wrapping_sub(1), table)
    }
    unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Link) {
        let [table, key] = link_to_ints(value);
        leaf.array().set(2 * ndx, table); // Throws
        leaf.array().set(2 * ndx + 1, key); // Throws
    }
    unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Link) {
        let [table, key] = link_to_ints(value);
        leaf.array().insert(2 * ndx, table); // Throws
        leaf.array().insert(2 * ndx + 1, key); // Throws
    }
    unsafe fn find_first(leaf: Leaf<'_>, value: Link) -> Option<usize> {
        let array = leaf.array();
        let [table, key] = link_to_ints(value);
        let mut pos = 0;
        loop {
            pos = array.find_first(table, pos)?;
            if pos % 2 == 0 && array.get(pos + 1) == key {
                return Some(pos / 2);
            }
            pos += 1;
        }
    }
}

/// `ArrayString` and `ArrayBinary`. `$to` and `$from` convert between `StringData` and the type of
/// the functions in `$class`.
macro_rules! bytes_leaf {
    ($E:ident, $kind:ident, $class:ident, $to:expr, $from:expr) => {
        // SAFETY: this is the class of the leaf array.
        unsafe impl Bpt for $E {
            const KIND: Kind = Kind::$kind;
            fn get(leaf: Leaf<'_>, ndx: usize) -> Str {
                // SAFETY: the leaf is of this class and has the element.
                $to(unsafe { $class::get(at::<Self>(leaf, ndx), ndx) })
            }
            unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: Str) {
                // SAFETY: same contract. The leaf is of this class and has the element.
                unsafe { $class::set(at::<Self>(leaf, ndx), ndx, $from(value)) } // Throws
            }
            unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: Str) {
                // SAFETY: same contract. The leaf is of this class and has at least `ndx` elements.
                unsafe { $class::insert(before::<Self>(leaf, ndx), ndx, $from(value)) } // Throws
            }
            unsafe fn find_first(leaf: Leaf<'_>, value: Str) -> Option<usize> {
                // SAFETY: same contract. The leaf is of this class.
                found(unsafe { $class::find_first(before::<Self>(leaf, 0), $from(value), 0, leaf.len()) })
            }
            fn swap(tree: Tree<'_, Self>, ndx1: usize, ndx2: usize) {
                let mut value1 = SwapBuffer::new(tree.get(ndx1)); // Throws
                let mut value2 = SwapBuffer::new(tree.get(ndx2)); // Throws
                // SAFETY: the buffers have the data.
                unsafe {
                    tree.set(ndx1, value2.get()); // Throws
                    tree.set(ndx2, value1.get()); // Throws
                }
                drop(value2);
            }
        }
    };
}
bytes_leaf!(
    StrE,
    String,
    array_string,
    |v| v,
    |v| v
);
bytes_leaf!(
    BinE,
    Binary,
    array_binary,
    |v: BinaryData| Str { data: v.data, size: v.size },
    |v: Str| BinaryData { data: v.data, size: v.size }
);

/// A copy of a string or binary value, because the first `set` of a swap may move the bytes of the
/// other value.
struct SwapBuffer {
    data: LocalString,
    is_null: bool,
}

impl SwapBuffer {
    /// `value` must come from a tree that did not change since.
    fn new(value: Str) -> Self {
        // SAFETY: the data is that of an element of the tree.
        let data = unsafe { LocalString::from_bytes(value.as_bytes().unwrap_or_default()) }; // Throws
        SwapBuffer { data, is_null: value.is_null() }
    }

    /// The value, whose data is in this buffer.
    fn get(&mut self) -> Str {
        if self.is_null {
            return Str::NULL;
        }
        let bytes = self.data.bytes();
        Str { data: bytes.as_ptr(), size: bytes.len() }
    }
}

// SAFETY: this is the class of the leaf array.
unsafe impl Bpt for MixE {
    const KIND: Kind = Kind::Mixed;
    fn get(leaf: Leaf<'_>, ndx: usize) -> M {
        let mut value = M::NULL;
        // SAFETY: the leaf is of this class and has the element.
        unsafe { array_mixed::get(&mut value, at::<Self>(leaf, ndx), ndx) };
        value
    }
    unsafe fn set(leaf: Leaf<'_>, ndx: usize, value: M) {
        // SAFETY: same contract. The leaf is of this class and has the element.
        unsafe { array_mixed::set(at::<Self>(leaf, ndx), ndx, value) } // Throws
    }
    unsafe fn insert(leaf: Leaf<'_>, ndx: usize, value: M) {
        // SAFETY: same contract. The leaf is of this class and has at least `ndx` elements.
        unsafe { array_mixed::insert(before::<Self>(leaf, ndx), ndx, value) } // Throws
    }
    unsafe fn find_first(leaf: Leaf<'_>, value: M) -> Option<usize> {
        // SAFETY: same contract. The leaf is of this class.
        found(unsafe { array_mixed::find_first(before::<Self>(leaf, 0), value, 0, leaf.len()) })
    }
    /// String and binary values are moved into local buffers with `Mixed::use_buffer`.
    fn swap(tree: Tree<'_, Self>, ndx1: usize, ndx2: usize) {
        let has_bytes = |value: &M| value.is_type(data_type::STRING) || value.is_type(data_type::BINARY);
        // SAFETY: the values are those of the tree, until they use the buffers. Those live longer.
        unsafe {
            let mut buffer1 = LocalString::from_bytes(&[]);
            let mut buffer2 = LocalString::from_bytes(&[]);
            let mut value1 = tree.get(ndx1);
            let mut value2 = tree.get(ndx2);
            if has_bytes(&value1) {
                mixed::use_buffer(&mut value1, &mut *buffer1.ptr().cast()); // Throws
            }
            if has_bytes(&value2) {
                mixed::use_buffer(&mut value2, &mut *buffer2.ptr().cast()); // Throws
            }
            tree.set(ndx1, value2); // Throws
            tree.set(ndx2, value1); // Throws
            drop(buffer2);
        }
    }
}

// ---------------------------------------------------------------------------
// Leaves

/// A `BPlusTree<T>::LeafNode*`: a [`NodeRef`] that is a leaf of such a tree.
#[repr(transparent)]
pub(crate) struct LeafNode<'a, E>(NodeRef<'a>, PhantomData<E>);

impl<'a, E: Bpt> LeafNode<'a, E> {
    /// # Safety
    /// The node must be a leaf of a `BPlusTree<E>`.
    unsafe fn new(node: NodeRef<'a>) -> Self {
        LeafNode(node, PhantomData)
    }

    fn array(&self) -> Leaf<'a> {
        self.0.leaf()
    }

    /// The body of the lambda in `insert`: returns the new length of the leaf.
    ///
    /// # Safety
    /// As for [`Bpt::set`].
    pub(crate) unsafe fn insert(&self, ndx: usize, value: E::V) -> usize {
        let leaf = self.array();
        // SAFETY: same contract.
        unsafe { E::insert(leaf, ndx, value) }; // Throws
        leaf.len()
    }

    /// The body of the lambda in `erase`: returns the new length of the leaf.
    fn erase(&self, ndx: usize) -> usize {
        let leaf = self.array();
        leaf.erase(ndx); // Throws
        leaf.len()
    }
}

// ---------------------------------------------------------------------------
// Trees

/// `BPlusTree<T>(alloc)`
///
/// # Safety
/// `this` must point to memory of [`Bpt::TREE_SIZE`] for the tree, where it stays. `alloc` must be a
/// valid allocator that outlives it.
pub(crate) unsafe fn construct_tree<E: Bpt>(this: *mut u8, alloc: *const u8) {
    // SAFETY: same contract.
    unsafe { crate::bplustree::construct_tree(this, E::KIND, alloc) }
}

/// `~BPlusTree<T>()`: the destructor of the leaf cache has no effect.
///
/// # Safety
/// `this` must be a constructed tree that is not used again.
pub(crate) unsafe fn tree_d1(this: *mut u8) {
    // SAFETY: same contract.
    unsafe { base_d2(TreeRef::from_ptr(this)) }
}

/// Runs `f` with a local `BPlusTree<T>(alloc)`, which `attach` attaches to its nodes.
///
/// # Safety
/// `alloc` must be a valid allocator, and `attach` must attach the tree to one of this class in it.
pub(crate) unsafe fn with_tree<E: Bpt, R>(
    alloc: *const u8,
    attach: impl FnOnce(TreeRef<'_>),
    f: impl FnOnce(Tree<'_, E>) -> R,
) -> R {
    #[repr(C, align(16))]
    struct Buffer(UnsafeCell<[u8; L::BPlusTreeMixed_SIZE]>);
    const { assert!(E::TREE_SIZE <= size_of::<Buffer>()) }
    let construct = |this: *mut Buffer| {
        // SAFETY: same contract. The buffer has room for the tree, which stays in place.
        unsafe { construct_tree::<E>(this.cast(), alloc) }
    };
    // SAFETY: this destroys the tree that `construct` constructs.
    unsafe {
        with_object(
            construct,
            |this| tree_d1(this.cast()),
            |tree| {
                attach(TreeRef::from_ptr(tree.0.get().cast())); // Throws
                f(Tree::from_ptr(tree.0.get().cast())) // Throws
            },
        )
    }
}

/// A `BPlusTree<T>*`: a [`TreeRef`] to a tree of this class. The methods need it to be attached.
///
/// A string or binary value from the tree points into it, so its data is readable until the tree
/// changes.
#[repr(transparent)]
pub(crate) struct Tree<'t, E>(TreeRef<'t>, PhantomData<E>);

impl<E> Clone for Tree<'_, E> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<E> Copy for Tree<'_, E> {}

impl<'t, E: Bpt> Tree<'t, E> {
    /// # Safety
    /// As for [`TreeRef::from_ptr`]. The tree must be a `BPlusTree<E>`.
    pub(crate) unsafe fn from_ptr(tree: *const u8) -> Self {
        // SAFETY: same contract.
        Tree(unsafe { TreeRef::from_ptr(tree.cast_mut()) }, PhantomData)
    }

    fn cached_leaf(self) -> LeafNode<'t, E> {
        // SAFETY: the cached leaf is in the tree.
        unsafe { LeafNode::new(self.0.cached_leaf()) }
    }

    pub(crate) fn as_ptr(self) -> *mut u8 {
        self.0.as_ptr()
    }

    pub(crate) fn is_attached(self) -> bool {
        self.0.is_attached()
    }

    /// `size()`
    pub(crate) fn len(self) -> usize {
        self.0.len()
    }

    /// `get(ndx)`: from the cached leaf, else [`get_uncached`](Self::get_uncached).
    pub(crate) fn get(self, ndx: usize) -> E::V {
        match self.0.index_in_cached_leaf(ndx) {
            Some(ndx) => E::get(self.cached_leaf().array(), ndx),
            None => self.get_uncached(ndx), // Throws
        }
    }

    /// `get_uncached(ndx)`, which caches the leaf.
    pub(crate) fn get_uncached(self, ndx: usize) -> E::V {
        let mut value = None;
        self.access(ndx, |leaf, ndx| value = Some(E::get(leaf, ndx))); // Throws
        value.expect("the tree has this element")
    }

    fn access(self, ndx: usize, mut f: impl FnMut(Leaf<'_>, usize)) {
        // SAFETY: the function gets a leaf of this tree. Both callers use only that.
        unsafe { self.0.access(ndx, NodeFn::new(&mut |node, ndx| f(LeafNode::<E>::new(node).array(), ndx))) } // Throws
    }

    /// `set(ndx, value)`
    ///
    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable. It must not be in the
    /// tree.
    pub(crate) unsafe fn set(self, ndx: usize, value: E::V) {
        // SAFETY: same contract.
        self.access(ndx, |leaf, ndx| unsafe { E::set(leaf, ndx, value) }) // Throws
    }

    /// `insert(ndx, value)`
    ///
    /// # Safety
    /// As for [`set`](Self::set).
    pub(crate) unsafe fn insert(self, ndx: usize, value: E::V) {
        // SAFETY: same contract. The function gets a leaf of this tree, and uses only that.
        unsafe { self.0.insert_with(ndx, NodeFn::new(&mut |node, ndx| LeafNode::<E>::new(node).insert(ndx, value))) }
        // Throws
    }

    /// `erase(ndx)`
    pub(crate) fn erase(self, ndx: usize) {
        // SAFETY: the function gets a leaf of this tree, and uses only that.
        unsafe { self.0.erase_with(ndx, NodeFn::new(&mut |node, ndx| LeafNode::<E>::new(node).erase(ndx))) } // Throws
    }

    /// `clear()`
    pub(crate) fn clear(self) {
        // SAFETY: the root is a leaf of this tree.
        self.0.clear_with(|root| unsafe { LeafNode::<E>::new(root) }.array().clear()) // Throws
    }

    /// `swap(ndx1, ndx2)`
    pub(crate) fn swap(self, ndx1: usize, ndx2: usize) {
        E::swap(self, ndx1, ndx2) // Throws
    }

    /// `find_first(value)`
    ///
    /// # Safety
    /// The data of a string or binary, also in a `Mixed`, must be readable.
    pub(crate) unsafe fn find_first(self, value: E::V) -> Option<usize> {
        let mut result = None;
        // SAFETY: same contract. The function uses only the leaf.
        unsafe {
            self.traverse(|leaf, offset| {
                result = E::find_first(leaf, value).map(|ndx| ndx + offset);
                result.is_none()
            }); // Throws
        }
        result
    }

    /// Calls `f` with each leaf and the index of its first element, until that returns `false`.
    ///
    /// # Safety
    /// `f` must use the tree only through its argument.
    unsafe fn traverse(self, mut f: impl FnMut(Leaf<'_>, usize) -> bool) {
        let mut visit = |node: NodeRef<'_>, offset| {
            // SAFETY: the node is a leaf of this tree.
            if f(unsafe { LeafNode::<E>::new(node) }.array(), offset) {
                IteratorControl::AdvanceToNext
            } else {
                IteratorControl::Stop
            }
        };
        // SAFETY: same contract.
        unsafe { self.0.traverse(NodeFn::new(&mut visit)) }; // Throws
    }

    /// Calls `f` with each value and its index, in order.
    ///
    /// # Safety
    /// `f` must not use the tree.
    pub(crate) unsafe fn for_each(self, mut f: impl FnMut(E::V, usize)) {
        // SAFETY: same contract.
        unsafe {
            self.traverse(|leaf, offset| {
                (0..leaf.len()).for_each(|ndx| f(E::get(leaf, ndx), ndx + offset));
                true
            }) // Throws
        }
    }

    /// `get_all()`: copies of the values.
    pub(crate) fn get_all(self) -> LocalVec<E::V> {
        let mut all = LocalVec::new();
        all.reserve(self.len()); // Throws
        // SAFETY: the function does not use the tree.
        unsafe { self.for_each(|value, _| all.push(value)) }; // Throws
        all
    }

    /// `for_all(f)`: calls `f` with each value, in order, until that returns `false`.
    ///
    /// # Safety
    /// `f` must not use the tree.
    pub(crate) unsafe fn for_all(self, mut f: impl FnMut(E::V) -> bool) {
        // SAFETY: same contract.
        unsafe { self.traverse(|leaf, _| (0..leaf.len()).all(|ndx| f(E::get(leaf, ndx)))) } // Throws
    }
}

/// A function with the C++ name `$sym`.
macro_rules! export {
    ($sym:literal, fn($($arg:ident: $T:ty),*) $(-> $R:ty)? $body:block) => {
        const _: () = {
            #[export_name = $sym]
            extern "C-unwind" fn f($($arg: $T),*) $(-> $R)? $body
        };
    };
    ($sym:literal, noexcept fn($($arg:ident: $T:ty),*) $(-> $R:ty)? $body:block) => {
        const _: () = {
            #[export_name = $sym]
            extern "C" fn f($($arg: $T),*) $(-> $R)? $body
        };
    };
    // One that needs more than its types say. The body relies on what the C++ callers guarantee.
    ($sym:literal, unsafe fn($($arg:ident: $T:ty),*) $(-> $R:ty)? $body:block) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C-unwind" fn f($($arg: $T),*) $(-> $R)? $body
        };
    };
    ($sym:literal, unsafe noexcept fn($($arg:ident: $T:ty),*) $(-> $R:ty)? $body:block) => {
        const _: () = {
            #[export_name = $sym]
            unsafe extern "C" fn f($($arg: $T),*) $(-> $R)? $body
        };
    };
}

pub(crate) use export;
