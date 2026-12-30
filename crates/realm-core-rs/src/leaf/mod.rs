//! The accessors of leaves: the nodes with the values of one column in a cluster, or of a part of a collection.
//!
//! Each kind of leaf has a type here, whose format in the file is that of a C++ class. [`Leaf`] is any of them.
//!
//! An accessor that is attached to a node frees nothing when it is dropped. The node belongs to the parent, which has its ref.

mod backlinks;
mod big_blobs;
mod binaries;
mod blob;
pub(crate) mod child;
mod decimals;
mod fixed;
mod ints;
mod links;
mod mixed;
mod reals;
pub(crate) mod short_texts;
mod small_blobs;
mod texts;
mod timestamps;

use core::ptr::NonNull;

pub(crate) use binaries::{binary_in, Binaries};
pub(crate) use child::{Accessor, Child};
pub(crate) use decimals::Decimals;
pub(crate) use fixed::Fixed;
pub(crate) use ints::NullableInts;
pub(crate) use mixed::MixedValues;
pub(crate) use reals::{Real, Reals};
pub(crate) use texts::{text_in, Texts};
pub(crate) use timestamps::Timestamps;

use backlinks::Backlinks;
use links::TypedLinks;

use crate::abi::array::Array;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::cluster_tree::ClusterTree;
use crate::spec::Spec;
use crate::types::{data_type, Mixed, ObjLink, Timestamp};

/// The integer for null in a leaf of bools.
pub(crate) const BOOL_NULL: i64 = 3;

/// What an element of a leaf of bools says.
pub(crate) fn bool_of(element: i64) -> Option<bool> {
    (element != BOOL_NULL).then_some(element != 0)
}

macro_rules! leaf {
    ($($(#[$doc:meta])* $kind:ident($T:ty) $new:expr,)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub(crate) enum Kind {
            $($(#[$doc])* $kind,)*
        }

        /// The accessor of a leaf. Those that read or change elements panic if it is not attached.
        pub(crate) enum Leaf {
            $($kind($T),)*
        }

        impl Leaf {
            /// Not attached.
            ///
            /// # Safety
            /// `alloc` must be a valid allocator that outlives the accessor.
            pub(crate) unsafe fn new(kind: Kind, alloc: *const u8) -> Self {
                // SAFETY: same contract.
                unsafe {
                    match kind {
                        $(Kind::$kind => Leaf::$kind($new(alloc)),)*
                    }
                }
            }

            pub(crate) fn kind(&self) -> Kind {
                match self {
                    $(Leaf::$kind(_) => Kind::$kind,)*
                }
            }
        }

        // SAFETY: these are the functions of the accessor.
        unsafe impl Accessor for Leaf {
            fn root(&self) -> &Array {
                match self {
                    $(Leaf::$kind(leaf) => leaf.root(),)*
                }
            }
            fn root_mut(&mut self) -> &mut Array {
                match self {
                    $(Leaf::$kind(leaf) => leaf.root_mut(),)*
                }
            }
            unsafe fn init_from_ref(&mut self, r#ref: usize) {
                // SAFETY: same contract.
                unsafe {
                    match self {
                        $(Leaf::$kind(leaf) => leaf.init_from_ref(r#ref),)*
                    }
                }
            }
        }
    };
}
leaf! {
    Int(Array) Array::new,
    IntNull(NullableInts) NullableInts::new,
    /// A bool that is not null, which a cluster itself reads as [`Kind::BoolNull`].
    Bool(Array) Array::new,
    BoolNull(Array) Array::new,
    Float(Reals<f32>) Reals::new,
    Double(Reals<f64>) Reals::new,
    String(Texts) Texts::new,
    Binary(Binaries) Binaries::new,
    Mixed(MixedValues) MixedValues::new,
    Timestamp(Timestamps) Timestamps::new,
    Decimal(Decimals) Decimals::new,
    /// An `ObjectId` that is not null, which a cluster itself reads as [`Kind::ObjectIdNull`].
    ObjectId(Fixed<12>) Fixed::new,
    ObjectIdNull(Fixed<12>) Fixed::new,
    /// A `UUID` that is not null, which a cluster itself reads as [`Kind::UuidNull`].
    Uuid(Fixed<16>) Fixed::new,
    UuidNull(Fixed<16>) Fixed::new,
    /// The keys of objects, plus one. 0 is null.
    Key(Array) Array::new,
    TypedLink(TypedLinks) TypedLinks::new,
    Backlink(Backlinks) Backlinks::new,
    /// The refs of collections.
    Ref(Array) Array::new,
}

/// Runs the same code for each of the types that are not `Array`.
macro_rules! each {
    ($leaf:expr, $values:ident => $result:expr, $($other:tt)*) => {
        match $leaf {
            Leaf::IntNull($values) => $result,
            Leaf::Float($values) => $result,
            Leaf::Double($values) => $result,
            Leaf::String($values) => $result,
            Leaf::Binary($values) => $result,
            Leaf::Mixed($values) => $result,
            Leaf::Timestamp($values) => $result,
            Leaf::Decimal($values) => $result,
            Leaf::TypedLink($values) => $result,
            Leaf::ObjectId($values) | Leaf::ObjectIdNull($values) => $result,
            Leaf::Uuid($values) | Leaf::UuidNull($values) => $result,
            $($other)*
        }
    };
}

fn not_nullable<T: Default>(nullable: bool) -> Option<T> {
    (!nullable).then(T::default)
}

fn timestamp_of(value: &Mixed) -> Option<Timestamp> {
    let [seconds, rest] = value.w;
    // The value can be a null `Timestamp` that is not a null `Mixed`.
    let is_null = value.is_null() || (rest >> 32) as u8 != 0;
    (!is_null).then_some(Timestamp { seconds: seconds as i64, nanoseconds: rest as i32, is_null: false })
}

fn bytes_of<const N: usize>(value: &Mixed) -> Option<[u8; N]> {
    let bytes = value.payload_bytes();
    (!value.is_null()).then(|| *bytes.first_chunk().expect("an id has at most 16 bytes"))
}

fn mixed_of<const N: usize>(data_type: i32, value: Option<[u8; N]>) -> Mixed {
    value.map_or(Mixed::NULL, |value| Mixed::from_bytes(data_type, &value))
}

impl Leaf {

    pub(crate) fn len(&self) -> usize {
        each!(self, values => values.len(),
            _ => self.root().len(),
        )
    }

    pub(crate) fn node_ref(&self) -> usize {
        self.root().node_ref()
    }

    /// The array of a leaf that is only one, with an integer for each value.
    pub(crate) fn array(&self) -> &Array {
        match self {
            Leaf::Int(array) | Leaf::Bool(array) | Leaf::BoolNull(array) => array,
            Leaf::Key(array) | Leaf::Ref(array) => array,
            _ => unreachable!("the leaf is not an array of integers"),
        }
    }

    /// As [`array`](Self::array).
    pub(crate) fn array_mut(&mut self) -> &mut Array {
        match self {
            Leaf::Int(array) | Leaf::Bool(array) | Leaf::BoolNull(array) => array,
            Leaf::Key(array) | Leaf::Ref(array) => array,
            _ => unreachable!("the leaf is not an array of integers"),
        }
    }

    /// # Safety
    /// As for [`Array::set_parent`], with the ref of a leaf of this kind at the index, or room for one.
    pub(crate) unsafe fn set_parent(&mut self, parent: *mut u8, ndx: usize) {
        // SAFETY: same contract.
        unsafe { self.root_mut().set_parent((parent, ndx)) }
    }

    /// Attaches the leaf to the node whose ref the parent has.
    ///
    /// # Safety
    /// There must be a parent.
    pub(crate) unsafe fn init_from_parent(&mut self) {
        // SAFETY: same contract. The parent has the ref of a leaf of this kind.
        unsafe {
            let r#ref = self.root_mut().as_mut_ptr().get_ref_from_parent();
            self.init_from_ref(r#ref)
        }
    }

    /// Tells a leaf of texts about its column. The tree of an old dictionary has no table.
    ///
    /// # Safety
    /// `tree` must be that of the table with this column, and outlive the accessor.
    pub(crate) unsafe fn set_spec(&mut self, tree: &ClusterTree, col_ndx: usize) {
        if let (Leaf::String(texts), Some(table)) = (self, tree.owner()) {
            let spec = NonNull::new(table.spec_ptr().cast::<Spec>()).expect("a table has a spec");
            // SAFETY: same contract.
            unsafe { texts.set_column(spec, table.leaf_ndx2spec_ndx(col_ndx)) }
        }
    }

    /// Attaches the leaf to a new node without elements.
    pub(crate) fn create(&mut self) {
        each!(self, values => values.create(), // Throws
            Leaf::Backlink(_) | Leaf::Ref(_) => self.root_mut().create(L::NodeHeader_type_HasRefs, false, 0, 0), // Throws
            _ => self.root_mut().create(L::NodeHeader_type_Normal, false, 0, 0), // Throws
        )
    }

    /// Inserts the value, or for null what [`insert_default`](Self::insert_default) does. Backlinks and refs start with none.
    ///
    /// # Safety
    /// A value that is not null must be of the type for this kind, which must not be `Mixed`, `Key` or `TypedLink`. The data of
    /// a text or a binary must be readable, and not be in this leaf.
    pub(crate) unsafe fn insert_value(&mut self, ndx: usize, value: &Mixed, nullable: bool) {
        if value.is_null() {
            return self.insert_default(ndx, nullable); // Throws
        }
        let [low, high] = value.w;
        match self {
            Leaf::Int(array) => array.insert(ndx, low as i64), // Throws
            Leaf::IntNull(ints) => ints.insert(ndx, Some(low as i64)), // Throws
            Leaf::Bool(array) | Leaf::BoolNull(array) => array.insert(ndx, i64::from(low as u8 != 0)), // Throws
            Leaf::Float(reals) => reals.insert(ndx, Some(f32::from_bits(low as u32))), // Throws
            Leaf::Double(reals) => reals.insert(ndx, Some(f64::from_bits(low))), // Throws
            // SAFETY: same contract.
            Leaf::String(texts) => texts.insert(ndx, unsafe { value.get_string().as_bytes() }), // Throws
            // SAFETY: same contract.
            Leaf::Binary(binaries) => binaries.insert(ndx, unsafe { value.get_string().as_bytes() }), // Throws
            Leaf::Timestamp(timestamps) => timestamps.insert(ndx, timestamp_of(value)), // Throws
            Leaf::Decimal(decimals) => decimals.insert(ndx, Decimal128 { w: [low, high] }), // Throws
            Leaf::ObjectId(ids) | Leaf::ObjectIdNull(ids) => ids.insert(ndx, bytes_of(value)), // Throws
            Leaf::Uuid(ids) | Leaf::UuidNull(ids) => ids.insert(ndx, bytes_of(value)), // Throws
            Leaf::Backlink(_) | Leaf::Ref(_) => self.root_mut().insert(ndx, 0), // Throws
            Leaf::Mixed(_) | Leaf::Key(_) | Leaf::TypedLink(_) => unreachable!(),
        }
    }

    /// Sets the element. Null must be a value that the leaf can have.
    ///
    /// # Safety
    /// As for [`insert_value`](Self::insert_value). This must not be a leaf of backlinks or refs.
    pub(crate) unsafe fn set_value(&mut self, ndx: usize, value: &Mixed) {
        let is_null = value.is_null();
        let [low, high] = value.w;
        match self {
            Leaf::Int(array) if !is_null => array.set(ndx, low as i64), // Throws
            Leaf::IntNull(ints) => ints.set(ndx, (!is_null).then_some(low as i64)), // Throws
            Leaf::Bool(array) | Leaf::BoolNull(array) => {
                array.set(ndx, if is_null { BOOL_NULL } else { i64::from(low as u8 != 0) }) // Throws
            }
            Leaf::Float(reals) => reals.set(ndx, (!is_null).then(|| f32::from_bits(low as u32))), // Throws
            Leaf::Double(reals) => reals.set(ndx, (!is_null).then(|| f64::from_bits(low))), // Throws
            // SAFETY: same contract.
            Leaf::String(texts) => texts.set(ndx, unsafe { value.get_string().as_bytes() }), // Throws
            // SAFETY: same contract.
            Leaf::Binary(binaries) => binaries.set(ndx, unsafe { value.get_string().as_bytes() }), // Throws
            Leaf::Timestamp(timestamps) => timestamps.set(ndx, timestamp_of(value)), // Throws
            Leaf::Decimal(decimals) => {
                decimals.set(ndx, if is_null { Decimal128::null() } else { Decimal128 { w: [low, high] } }) // Throws
            }
            Leaf::ObjectId(ids) | Leaf::ObjectIdNull(ids) => ids.set(ndx, bytes_of(value)), // Throws
            Leaf::Uuid(ids) | Leaf::UuidNull(ids) => ids.set(ndx, bytes_of(value)), // Throws
            _ => unreachable!(),
        }
    }

    /// The element. The data of a text or a binary is in the leaf.
    pub(crate) fn get_any(&self, ndx: usize) -> Mixed {
        let real = |data_type, bits: Option<u64>| bits.map_or(Mixed::NULL, |bits| Mixed::new(data_type, [bits, 0]));
        match self {
            Leaf::Int(array) => Mixed::from_int(array.get(ndx)),
            Leaf::Backlink(links) => Mixed::from_int(links.root().get(ndx)),
            Leaf::IntNull(ints) => ints.get(ndx).map_or(Mixed::NULL, Mixed::from_int),
            Leaf::Bool(array) => Mixed::from_bool(array.get(ndx) != 0),
            Leaf::BoolNull(array) => bool_of(array.get(ndx)).map_or(Mixed::NULL, Mixed::from_bool),
            Leaf::Float(reals) => real(data_type::FLOAT, reals.get(ndx).map(Real::bits)),
            Leaf::Double(reals) => real(data_type::DOUBLE, reals.get(ndx).map(Real::bits)),
            Leaf::String(texts) => Mixed::of_text(texts.get(ndx)),
            Leaf::Binary(binaries) => Mixed::of_binary(binaries.get(ndx)),
            Leaf::Mixed(values) => values.get(ndx),
            Leaf::Timestamp(timestamps) => timestamps.get(ndx).map_or(Mixed::NULL, |value| {
                Mixed::new(data_type::TIMESTAMP, [value.seconds as u64, u64::from(value.nanoseconds as u32)])
            }),
            Leaf::Decimal(decimals) => {
                let value = decimals.get(ndx);
                if value.is_null() { Mixed::NULL } else { Mixed::new(data_type::DECIMAL, value.w) }
            }
            Leaf::ObjectId(ids) => mixed_of(data_type::OBJECT_ID, Some(ids.bytes(ndx))),
            Leaf::ObjectIdNull(ids) => mixed_of(data_type::OBJECT_ID, ids.get(ndx)),
            Leaf::Uuid(ids) => mixed_of(data_type::UUID, Some(ids.bytes(ndx))),
            Leaf::UuidNull(ids) => mixed_of(data_type::UUID, ids.get(ndx)),
            Leaf::Key(array) => match array.get(ndx) {
                0 => Mixed::NULL,
                key => Mixed::new(data_type::LINK, [(key - 1) as u64, 0]),
            },
            Leaf::TypedLink(links) => match links.get(ndx) {
                link if link.truthy() => Mixed::from_link(link),
                _ => Mixed::NULL,
            },
            Leaf::Ref(_) => unreachable!("no caller asks for these"),
        }
    }

    /// Inserts null, or zero, false or empty.
    fn insert_default(&mut self, ndx: usize, nullable: bool) {
        match self {
            Leaf::Int(_) | Leaf::Key(_) | Leaf::Backlink(_) | Leaf::Ref(_) => self.root_mut().insert(ndx, 0), // Throws
            Leaf::IntNull(ints) => ints.insert(ndx, not_nullable(nullable)), // Throws
            Leaf::Bool(array) | Leaf::BoolNull(array) => array.insert(ndx, if nullable { BOOL_NULL } else { 0 }), // Throws
            Leaf::Float(reals) => reals.insert(ndx, not_nullable(nullable)), // Throws
            Leaf::Double(reals) => reals.insert(ndx, not_nullable(nullable)), // Throws
            Leaf::String(texts) => texts.insert(ndx, not_nullable(nullable)), // Throws
            Leaf::Binary(binaries) => binaries.insert(ndx, not_nullable(nullable)), // Throws
            // SAFETY: null has no data.
            Leaf::Mixed(values) => unsafe { values.insert(ndx, &Mixed::NULL) }, // Throws
            Leaf::Timestamp(timestamps) => {
                let zero = Timestamp { seconds: 0, nanoseconds: 0, is_null: false };
                timestamps.insert(ndx, (!nullable).then_some(zero)) // Throws
            }
            Leaf::Decimal(decimals) => {
                decimals.insert(ndx, if nullable { Decimal128::null() } else { Decimal128::new() }) // Throws
            }
            Leaf::ObjectId(ids) | Leaf::ObjectIdNull(ids) => ids.insert(ndx, not_nullable(nullable)), // Throws
            Leaf::Uuid(ids) | Leaf::UuidNull(ids) => ids.insert(ndx, not_nullable(nullable)), // Throws
            Leaf::TypedLink(links) => links.insert(ndx, ObjLink::NULL), // Throws
        }
    }

    /// Appends null, or zero, false or empty.
    pub(crate) fn add_default(&mut self, nullable: bool) {
        self.insert_default(self.len(), nullable) // Throws
    }

    pub(crate) fn erase(&mut self, ndx: usize) {
        each!(self, values => values.remove(ndx), // Throws
            Leaf::Backlink(links) => links.remove(ndx), // Throws
            _ => self.root_mut().remove(ndx), // Throws
        )
    }

    pub(crate) fn clear(&mut self) {
        match self {
            Leaf::IntNull(ints) => ints.clear(), // Throws
            Leaf::Float(reals) => reals.truncate(0), // Throws
            Leaf::Double(reals) => reals.truncate(0), // Throws
            Leaf::String(texts) => texts.clear(), // Throws
            Leaf::Binary(binaries) => binaries.clear(), // Throws
            Leaf::Mixed(values) => values.clear(), // Throws
            Leaf::Timestamp(timestamps) => timestamps.clear(), // Throws
            _ => self.root_mut().truncate(0), // Throws
        }
    }

    /// Moves the elements from `ndx` to the end of `dst`, which must be of the same kind.
    pub(crate) fn move_to(&mut self, dst: &mut Leaf, ndx: usize) {
        match (self, dst) {
            (Leaf::IntNull(from), Leaf::IntNull(to)) => from.move_to(to, ndx), // Throws
            (Leaf::Float(from), Leaf::Float(to)) => from.move_to(to, ndx), // Throws
            (Leaf::Double(from), Leaf::Double(to)) => from.move_to(to, ndx), // Throws
            (Leaf::String(from), Leaf::String(to)) => from.move_to(to, ndx), // Throws
            (Leaf::Binary(from), Leaf::Binary(to)) => from.move_to(to, ndx), // Throws
            (Leaf::Mixed(from), Leaf::Mixed(to)) => from.move_to(to, ndx), // Throws
            (Leaf::Timestamp(from), Leaf::Timestamp(to)) => from.move_to(to, ndx), // Throws
            (Leaf::Decimal(from), Leaf::Decimal(to)) => from.move_to(to, ndx), // Throws
            (Leaf::ObjectId(from), Leaf::ObjectId(to)) => from.move_to(to, ndx), // Throws
            (Leaf::ObjectIdNull(from), Leaf::ObjectIdNull(to)) => from.move_to(to, ndx), // Throws
            (Leaf::Uuid(from), Leaf::Uuid(to)) => from.move_to(to, ndx), // Throws
            (Leaf::UuidNull(from), Leaf::UuidNull(to)) => from.move_to(to, ndx), // Throws
            (Leaf::TypedLink(from), Leaf::TypedLink(to)) => from.move_to(to, ndx), // Throws
            (from, to) => {
                assert!(from.kind() == to.kind());
                from.root_mut().move_to(to.root_mut(), ndx) // Throws
            }
        }
    }
}

macro_rules! variant {
    ($($(#[$doc:meta])* $get:ident, $get_mut:ident -> $kind:ident($T:ty);)*) => {
        impl Leaf {
            $(
                $(#[$doc])*
                #[inline]
                pub(crate) fn $get(&self) -> &$T {
                    if let Leaf::$kind(values) = self { values } else { unreachable!("the leaf is of this kind") }
                }

                pub(crate) fn $get_mut(&mut self) -> &mut $T {
                    if let Leaf::$kind(values) = self { values } else { unreachable!("the leaf is of this kind") }
                }
            )*
        }
    };
}
variant! {
    nullable_ints, nullable_ints_mut -> IntNull(NullableInts);
    floats, floats_mut -> Float(Reals<f32>);
    doubles, doubles_mut -> Double(Reals<f64>);
    texts, texts_mut -> String(Texts);
    binaries, binaries_mut -> Binary(Binaries);
    mixed, mixed_mut -> Mixed(MixedValues);
    timestamps, timestamps_mut -> Timestamp(Timestamps);
    decimals, decimals_mut -> Decimal(Decimals);
    object_ids, object_ids_mut -> ObjectIdNull(Fixed<12>);
    uuids, uuids_mut -> UuidNull(Fixed<16>);
    links, links_mut -> TypedLink(TypedLinks);
    backlinks, backlinks_mut -> Backlink(Backlinks);
}
