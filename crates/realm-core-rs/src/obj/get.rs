//! Reading the values of an object.

use core::slice;

use super::*;
use crate::array::get_from_header;
use crate::abi::array::{header_at, translate, HEADER_SIZE};
use crate::array_fixed_bytes::{object_id, uuid, Opt};
use crate::cluster::leaf::Leaf;
use crate::short_string;
use crate::uuid::UuidV;

/// A type that `_get<T>(ColKey::Idx)` reads from a leaf.
pub(super) trait Field {
    /// The class of the leaf.
    const KIND: Kind;
    /// # Safety
    /// The leaf must be an attached one of this class, with more than `row` elements.
    unsafe fn read(leaf: Leaf, row: usize) -> Self;
}

macro_rules! fields {
    ($($T:ty, $kind:ident, |$leaf:ident, $row:ident| $read:expr;)*) => {$(
        impl Field for $T {
            const KIND: Kind = Kind::$kind;
            unsafe fn read($leaf: Leaf, $row: usize) -> Self {
                $read
            }
        }
    )*};
}

/// A null of a `bool` column.
const NULL_BOOL: i64 = 3;

fields! {
    // SAFETY: the contract of `read`.
    Option<i64>, IntNull, |leaf, row| unsafe { leaf.nullable_ints().get(row) };
    bool, BoolNull, |leaf, row| leaf.array().get(row) != 0;
    Option<bool>, BoolNull, |leaf, row| match leaf.array().get(row) {
        NULL_BOOL => None,
        value => Some(value != 0),
    };
    f32, Float, |leaf, row| leaf.floats().get(row);
    Option<f32>, Float, |leaf, row| leaf.floats().get_nullable(row);
    f64, Double, |leaf, row| leaf.doubles().get(row);
    Option<f64>, Double, |leaf, row| leaf.doubles().get_nullable(row);
    // SAFETY: the contract of `read`.
    Timestamp, Timestamp, |leaf, row| unsafe {
        let (seconds, nanoseconds) = leaf.timestamps();
        match seconds.get(row) {
            Some(seconds) => Timestamp { seconds, nanoseconds: nanoseconds.get(row) as i32, is_null: false },
            None => Timestamp { seconds: 0, nanoseconds: 0, is_null: true },
        }
    };
    // SAFETY: the contract of `read`.
    Decimal128, Decimal, |leaf, row| unsafe { crate::array_decimal128::get(leaf.as_ptr(), row) };
    // SAFETY: the contract of `read`.
    OptObjectId, ObjectIdNull, |leaf, row| OptObjectId(unsafe { object_id::null_get(leaf.as_ptr(), row) });
    // SAFETY: the contract of `read`. The function writes the result.
    Option<UuidV>, UuidNull, |leaf, row| unsafe {
        let mut value = Opt::from(None);
        uuid::null_get(&mut value, leaf.as_ptr(), row);
        Opt::read(&value).map(|bytes| UuidV { bytes })
    };
    // SAFETY: the contract of `read`. The function writes the result.
    Mixed, Mixed, |leaf, row| unsafe {
        let mut value = Mixed::NULL;
        crate::array_mixed::get(&mut value, leaf.as_ptr(), row);
        value
    };
    // The leaf has the key plus one, so that 0 is null.
    LinkKey, Key, |leaf, row| LinkKey(leaf.array().get(row).wrapping_sub(1));
    ObjLink, TypedLink, |leaf, row| match leaf.array().get(2 * row) {
        0 => ObjLink::NULL,
        table => ObjLink::new(
            leaf.array().get(2 * row + 1).wrapping_sub(1),
            table.wrapping_sub(1) as u32 & TABLE_KEY_NULL,
        ),
    };
}

/// The class of the leaves of a column that is not a collection. There is none for backlinks, or for
/// a type that no column has.
pub(super) fn column_kind(col: i64) -> Option<Kind> {
    let kind = match col_type(col) {
        CT_INT if col_has(col, ATTR_NULLABLE) => Kind::IntNull,
        CT_INT => Kind::Int,
        CT_BOOL => Kind::BoolNull,
        CT_FLOAT => Kind::Float,
        CT_DOUBLE => Kind::Double,
        CT_STRING => Kind::String,
        CT_BINARY => Kind::Binary,
        CT_MIXED => Kind::Mixed,
        CT_TIMESTAMP => Kind::Timestamp,
        CT_LINK => Kind::Key,
        CT_OBJECTID => Kind::ObjectIdNull,
        CT_DECIMAL => Kind::Decimal,
        CT_TYPEDLINK => Kind::TypedLink,
        CT_UUID => Kind::UuidNull,
        _ => return None,
    };
    Some(kind)
}

/// The key that a link has. It can be that of a tombstone.
#[derive(Clone, Copy)]
pub(super) struct LinkKey(pub(super) i64);

/// `std::optional<ObjectId>`, as C++ returns it.
#[derive(Clone, Copy)]
pub(super) struct OptObjectId(pub(super) R2);

impl OptObjectId {
    fn is_some(self) -> bool {
        self.0.hi >> 32 & 0xff != 0
    }
    /// The 12 bytes, then zeros.
    pub(super) fn value(self) -> R2 {
        R2 { lo: self.0.lo, hi: self.0.hi & 0xffff_ffff }
    }
}

/// `ArrayString::get(header, ndx, alloc)`, without an accessor. The result points into the leaf.
///
/// # Safety
/// `header` must be that of a leaf of an `ArrayString` that has no enumerated strings, with more
/// than `ndx` elements, in memory that `alloc` manages.
unsafe fn string_in(header: *const u8, ndx: usize, alloc: *const u8) -> StringData {
    // SAFETY: same contract. A leaf without refs has blocks of the same width.
    unsafe {
        let node = header_at(header);
        if node.has_refs() {
            let BinaryData { data, size } = binary_in(header, ndx, alloc);
            // The last byte is a zero.
            return if data.is_null() { StringData::NULL } else { StringData { data, size: size.wrapping_sub(1) } };
        }
        let width = node.width();
        if width == 0 {
            return StringData::NULL;
        }
        let block = slice::from_raw_parts(header.add(HEADER_SIZE + ndx * width), width);
        short_string::decode(block)
            .map_or(StringData::NULL, |text| StringData { data: text.as_ptr(), size: text.len() })
    }
}

/// `ArrayBinary::get(header, ndx, alloc)`, without an accessor. The result points into the leaf.
///
/// # Safety
/// `header` must be that of a leaf of an `ArrayBinary` with more than `ndx` elements, in memory
/// that `alloc` manages.
unsafe fn binary_in(header: *const u8, ndx: usize, alloc: *const u8) -> BinaryData {
    // SAFETY: same contract. Each element of a leaf of big blobs is 0 or the ref of a blob.
    unsafe {
        if !header_at(header).context_flag() {
            return crate::array_blobs_small::get_static(header, ndx, alloc);
        }
        let blob = get_from_header(header, ndx) as usize;
        if blob == 0 {
            return BinaryData::NULL;
        }
        let blob = translate(alloc, blob);
        let node = header_at(blob);
        // Only `get_at` can read a value that is split over nodes.
        if node.context_flag() {
            return BinaryData::NULL;
        }
        BinaryData { data: blob.add(HEADER_SIZE), size: node.size() }
    }
}

impl Obj {
    /// The ref in the slot of a column.
    ///
    /// # Safety
    /// The accessor must be up to date, and its table must have a column with this index.
    pub(super) unsafe fn column_ref(&self, idx: u32) -> usize {
        // SAFETY: the memory is that of the cluster of the object.
        unsafe { get_from_header(self.mem.get().addr, idx as usize + 1) as usize }
    }

    /// `T values(alloc); values.init_from_ref(ref);` for the leaf of a column. `read` also gets the
    /// row of the object in it.
    ///
    /// # Safety
    /// As for [`column_ref`](Self::column_ref), and `kind` must be a class that can read the
    /// leaves of the column.
    pub(super) unsafe fn with_leaf<R>(&self, kind: Kind, idx: u32, read: impl FnOnce(Leaf, usize) -> R) -> R {
        let table = self.unchecked_table();
        let mut buf = LeafBuf::new();
        // SAFETY: same contract. The buffer stays in place.
        let leaf = unsafe {
            let leaf = buf.construct(kind, table.allocator());
            leaf.set_spec(&table.clusters, idx as usize);
            leaf.init_from_ref(self.column_ref(idx)); // Throws
            leaf
        };
        read(leaf, self.row.get())
    }

    /// The value in a column, as the accessor has it.
    ///
    /// # Safety
    /// As for [`with_leaf`](Self::with_leaf), with the class of `T`.
    pub(super) unsafe fn current_field<T: Field>(&self, idx: u32) -> T {
        // SAFETY: same contract. The leaves of a cluster have a value for each of its rows.
        unsafe { self.with_leaf(T::KIND, idx, |leaf, row| T::read(leaf, row)) } // Throws
    }

    /// `_get<T>(ColKey::Idx)`
    ///
    /// # Safety
    /// The table must have a column with this index, whose leaves the class of `T` can read.
    pub(super) unsafe fn field<T: Field>(&self, idx: u32) -> T {
        self.refresh(); // Throws
        // SAFETY: same contract. The accessor is up to date now.
        unsafe { self.current_field(idx) } // Throws
    }

    /// `_get<int64_t>(ColKey::Idx)`: an integer, or the ref of a collection.
    ///
    /// # Safety
    /// The table must have a column with this index that is not nullable, with integers or refs.
    pub(crate) unsafe fn int_field(&self, idx: u32) -> i64 {
        self.refresh(); // Throws
        // SAFETY: same contract. The accessor is up to date now.
        unsafe {
            let header = translate(self.unchecked_table().allocator(), self.column_ref(idx));
            get_from_header(header, self.row.get())
        }
    }

    /// `_get<StringData>(ColKey::Idx)`
    ///
    /// # Safety
    /// The table must have a column with this index that has strings.
    pub(super) unsafe fn string_field(&self, idx: u32) -> StringData {
        self.refresh(); // Throws
        let table = self.table(); // Throws
        // SAFETY: same contract. The accessor is up to date now.
        unsafe {
            if table.is_string_enum(table.leaf_ndx2spec_ndx(idx as usize)) {
                return self.with_leaf(Kind::String, idx, |leaf, row| crate::array_string::get(leaf.as_ptr(), row));
            }
            let alloc = table.allocator();
            string_in(translate(alloc, self.column_ref(idx)), self.row.get(), alloc)
        }
    }

    /// `_get<BinaryData>(ColKey::Idx)`
    ///
    /// # Safety
    /// The table must have a column with this index that has binaries.
    pub(super) unsafe fn binary_field(&self, idx: u32) -> BinaryData {
        self.refresh(); // Throws
        // SAFETY: same contract. The accessor is up to date now.
        unsafe {
            let alloc = self.unchecked_table().allocator();
            binary_in(translate(alloc, self.column_ref(idx)), self.row.get(), alloc)
        }
    }

    /// `_get<Mixed>(ColKey::Idx)`: null for a link to a tombstone.
    ///
    /// # Safety
    /// The table must have a column with this index that has values of any type.
    pub(super) unsafe fn mixed_field(&self, idx: u32) -> Mixed {
        // SAFETY: same contract.
        let value: Mixed = unsafe { self.field(idx) }; // Throws
        if value.is_unresolved_link() { Mixed::NULL } else { value }
    }

    /// `_get<ObjKey>(ColKey::Idx)`: null for a link to a tombstone.
    ///
    /// # Safety
    /// The table must have a column with this index that has links.
    pub(super) unsafe fn link_field(&self, idx: u32) -> i64 {
        // SAFETY: same contract.
        let LinkKey(key) = unsafe { self.field(idx) }; // Throws
        if key_unresolved(key) { NULL_KEY } else { key }
    }

    /// `get<ObjKey>(ColKey)`: the key that a link has, or [`NULL_KEY`].
    pub(crate) fn link_key(&self, col: i64) -> i64 {
        self.table().check_column(col); // Throws
        assert!(col_type(col) == CT_LINK && !col_has(col, ATTR_COLLECTION));
        // SAFETY: the table has the column, and it has links.
        unsafe { self.link_field(col_idx(col)) } // Throws
    }

    /// `get_any(ColKey)`. It throws if the object is not valid, or has no such column.
    pub(crate) fn value(&self, col: i64) -> Mixed {
        let table = self.table(); // Throws
        table.check_column(col); // Throws
        let idx = col_idx(col);
        // SAFETY: the table has the column, and its key says what is in it.
        unsafe {
            if col_has(col, ATTR_COLLECTION) {
                let collection = self.int_field(idx) as usize; // Throws
                return mixed_ref(collection, table_get_collection_type(table.as_ptr(), col) as i32);
            }
            // All of them throw as `refresh`.
            match col_type(col) {
                CT_INT if !col_has(col, ATTR_NULLABLE) => Mixed::from_int(self.int_field(idx)),
                CT_INT => self.field::<Option<i64>>(idx).map_or(Mixed::NULL, Mixed::from_int),
                CT_BOOL => self.field::<Option<bool>>(idx).map_or(Mixed::NULL, Mixed::from_bool),
                CT_FLOAT => mixed_float(self.field(idx)),
                CT_DOUBLE => mixed_double(self.field(idx)),
                CT_STRING => self.string_field(idx).into(),
                CT_BINARY => mixed_binary(self.binary_field(idx)),
                CT_MIXED => self.mixed_field(idx),
                CT_TIMESTAMP => mixed_timestamp(self.field(idx)),
                CT_DECIMAL => mixed_decimal(self.field(idx)),
                CT_OBJECTID => {
                    let value: OptObjectId = self.field(idx);
                    let R2 { lo, hi } = value.value();
                    if value.is_some() { Mixed::new(data_type::OBJECT_ID, [lo, hi]) } else { Mixed::NULL }
                }
                CT_UUID => self
                    .field::<Option<UuidV>>(idx)
                    .map_or(Mixed::NULL, |value| Mixed::new(data_type::UUID, words(value.bytes))),
                CT_LINK => mixed_key(self.link_field(idx)),
                _ => unreachable_code(651),
            }
        }
    }

    /// `do_is_null<T>(ColKey::Idx)`
    ///
    /// # Safety
    /// As for [`with_leaf`](Self::with_leaf). The class must be one that has a null.
    pub(super) unsafe fn field_is_null(&self, kind: Kind, idx: u32) -> bool {
        // SAFETY: same contract.
        unsafe {
            self.with_leaf(kind, idx, |leaf, row| match kind {
                Kind::IntNull => Option::<i64>::read(leaf, row).is_none(),
                Kind::BoolNull => Option::<bool>::read(leaf, row).is_none(),
                Kind::Float => Option::<f32>::read(leaf, row).is_none(),
                Kind::Double => Option::<f64>::read(leaf, row).is_none(),
                Kind::String => crate::array_string::is_null(leaf.as_ptr(), row),
                Kind::Binary => crate::array_binary::is_null(leaf.as_ptr(), row),
                Kind::Mixed => Mixed::read(leaf, row).is_null(),
                Kind::Timestamp => leaf.timestamps().0.get(row).is_none(),
                // Also a link to a tombstone.
                Kind::Key => LinkKey::read(leaf, row).0 < 0,
                Kind::ObjectIdNull => object_id::is_null(leaf.as_ptr(), row),
                Kind::Decimal => Decimal128::read(leaf, row).is_null(),
                Kind::UuidNull => uuid::is_null(leaf.as_ptr(), row),
                Kind::Int | Kind::Bool | Kind::ObjectId | Kind::Uuid => false,
                Kind::TypedLink | Kind::Backlink | Kind::Ref => false,
            }) // Throws
        }
    }

    /// `is_null(ColKey)`
    pub(crate) fn is_null(&self, col: i64) -> bool {
        self.checked_refresh(); // Throws
        if !col_has(col, ATTR_NULLABLE) || col_has(col, ATTR_COLLECTION) {
            return false;
        }
        let kind = match column_kind(col) {
            None | Some(Kind::TypedLink) => unreachable_code(785),
            Some(kind) => kind,
        };
        assert!(self.table().leaf_ndx2colkey(col_idx(col) as usize) == col);
        // SAFETY: the accessor is up to date, and the table has the column. Its key says the class.
        unsafe { self.field_is_null(kind, col_idx(col)) } // Throws
    }
}

/// The two words of 16 bytes, as C++ returns them.
pub(super) fn words(bytes: [u8; 16]) -> [u64; 2] {
    let value = u128::from_le_bytes(bytes);
    [value as u64, (value >> 64) as u64]
}

pub(super) fn mixed_float(value: Option<f32>) -> Mixed {
    value.map_or(Mixed::NULL, |value| Mixed::new(data_type::FLOAT, [value.to_bits().into(), 0]))
}

pub(super) fn mixed_double(value: Option<f64>) -> Mixed {
    value.map_or(Mixed::NULL, Mixed::from_double)
}

pub(super) fn mixed_binary(value: BinaryData) -> Mixed {
    if value.is_null() {
        return Mixed::NULL;
    }
    Mixed::new(data_type::BINARY, [value.data as u64, value.size as u64])
}
