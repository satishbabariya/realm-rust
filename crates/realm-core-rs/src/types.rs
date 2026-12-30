//! Small C++ value types that many units pass around, defined once.
//!
//! This module needs no C++, so unit tests build it.
#![deny(clippy::undocumented_unsafe_blocks)]

use core::slice;

use crate::abi::decimal::Decimal128;
use crate::object_id::ObjectId;
use crate::uuid::Uuid;

#[cfg_attr(test, allow(unused_imports))]
pub use crate::printable::Printable;

/// The bytes of a `realm::StringData` or `realm::BinaryData`, or `None` for null, whose address is null.
///
/// # Safety
/// `data` must be null or readable for `size` bytes, which must not change during `'a`.
#[inline]
pub unsafe fn bytes_at<'a>(data: *const u8, size: usize) -> Option<&'a [u8]> {
    // SAFETY: the pointer is not null; the rest is the same contract.
    (!data.is_null()).then(|| unsafe { slice::from_raw_parts(data, size) })
}

#[cfg(not(test))]
pub(crate) use crate::table_ref::TableRef;

/// The ref of a node.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct NodeRef(usize);

impl NodeRef {
    /// # Safety
    /// `ref` must be that of a node of the kind of each accessor that gets this, in its allocator. The node must be there when they
    /// use it.
    #[inline]
    pub(crate) unsafe fn new(r#ref: usize) -> Self {
        assert!(r#ref != 0 && r#ref & 1 == 0, "a ref is an even number");
        NodeRef(r#ref)
    }

    /// The same for a number that says that there is no node if it is 0 or odd.
    ///
    /// # Safety
    /// As for [`new`](Self::new).
    #[inline]
    pub(crate) unsafe fn if_ref(number: usize) -> Option<Self> {
        (number != 0 && number & 1 == 0).then_some(NodeRef(number))
    }

    #[inline]
    pub(crate) fn get(self) -> usize {
        self.0
    }
}

/// `realm::MemRef`: the address and the ref of a node, or null.
#[derive(Clone, Copy)]
pub(crate) struct MemRef {
    addr: *mut u8,
    r#ref: usize,
}

impl MemRef {
    pub(crate) const NULL: Self = MemRef { addr: core::ptr::null_mut(), r#ref: 0 };

    /// # Safety
    /// This must be a node of the kind of each accessor that gets it, in its allocator. The node must be there when they use it.
    #[inline]
    pub(crate) unsafe fn new(addr: *mut u8, r#ref: usize) -> Self {
        MemRef { addr, r#ref }
    }

    #[inline]
    pub(crate) fn addr(self) -> *mut u8 {
        self.addr
    }

    #[inline]
    pub(crate) fn node_ref(self) -> usize {
        self.r#ref
    }

    /// The ref of the node, which there must be.
    pub(crate) fn node(self) -> NodeRef {
        // SAFETY: this is what `new` asks for.
        unsafe { NodeRef::new(self.r#ref) }
    }
}

/// A point in time, from the start of 1970. Both parts have the same sign.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: i32,
}

/// `realm::DataType::Type`.
pub mod data_type {
    pub const INT: i32 = 0;
    pub const BOOL: i32 = 1;
    pub const STRING: i32 = 2;
    pub const BINARY: i32 = 4;
    pub const TIMESTAMP: i32 = 8;
    pub const FLOAT: i32 = 9;
    pub const DOUBLE: i32 = 10;
    pub const DECIMAL: i32 = 11;
    pub const LINK: i32 = 12;
    pub const OBJECT_ID: i32 = 15;
    pub const TYPED_LINK: i32 = 16;
    pub const UUID: i32 = 17;
    /// The nested collections, which only a [`Mixed`](super::Mixed) has.
    pub const LIST: i32 = 19;
    pub const SET: i32 = 20;
    pub const DICTIONARY: i32 = 21;
    /// The type of a value in a query.
    pub const TYPE_OF_VALUE: i32 = 18;
}

/// A value of any type, or null. The data of a string or a binary is somewhere else, such as in the file or in an argument, and
/// stays there during `'a`.
#[derive(Clone, Copy)]
pub enum Mixed<'a> {
    Null,
    Int(i64),
    Bool(bool),
    Float(f32),
    Double(f64),
    String(&'a [u8]),
    Binary(&'a [u8]),
    Timestamp(Timestamp),
    Decimal(Decimal128),
    ObjectId(ObjectId),
    Uuid(Uuid),
    /// The key of an object of the table that the column links to.
    Link(i64),
    TypedLink(ObjLink),
    /// The type of a value in a query: a bit for each type that it can be.
    TypeOfValue(i64),
    /// A nested collection, with its root if it has nodes.
    List(Option<NodeRef>),
    Set(Option<NodeRef>),
    Dictionary(Option<NodeRef>),
}

/// Methods that give the value if it has this type, and `None` for null and for any other type.
macro_rules! as_type {
    ($($name:ident: $variant:ident => $type:ty;)*) => {$(
        #[inline]
        pub(crate) const fn $name(&self) -> Option<$type> {
            match *self {
                Mixed::$variant(value) => Some(value),
                _ => None,
            }
        }
    )*};
}

impl<'a> Mixed<'a> {
    pub const NULL: Mixed<'static> = Mixed::Null;

    as_type! {
        as_int: Int => i64;
        as_bool: Bool => bool;
        as_float: Float => f32;
        as_double: Double => f64;
        as_timestamp: Timestamp => Timestamp;
        as_decimal: Decimal => Decimal128;
        as_object_id: ObjectId => ObjectId;
        as_uuid: Uuid => Uuid;
        as_link: TypedLink => ObjLink;
    }

    pub const fn from_int(value: i64) -> Self {
        Mixed::Int(value)
    }
    pub const fn from_bool(value: bool) -> Self {
        Mixed::Bool(value)
    }
    /// A string, or null.
    pub fn text(text: Option<&'a [u8]>) -> Self {
        text.map_or(Mixed::Null, Mixed::String)
    }
    /// A binary, or null.
    pub fn binary(bytes: Option<&'a [u8]>) -> Self {
        bytes.map_or(Mixed::Null, Mixed::Binary)
    }
    /// The value that a column of this type has if it can not be null: zero, false or empty.
    pub(crate) fn zero(data_type: i32) -> Self {
        match data_type {
            data_type::INT => Mixed::Int(0),
            data_type::BOOL => Mixed::Bool(false),
            data_type::STRING => Mixed::String(b""),
            data_type::BINARY => Mixed::Binary(b""),
            data_type::TIMESTAMP => Mixed::Timestamp(Timestamp::default()),
            data_type::FLOAT => Mixed::Float(0.0),
            data_type::DOUBLE => Mixed::Double(0.0),
            data_type::DECIMAL => Mixed::Decimal(Decimal128::new()),
            data_type::OBJECT_ID => Mixed::ObjectId(ObjectId([0; 12])),
            data_type::UUID => Mixed::Uuid(Uuid([0; 16])),
            _ => Mixed::Null,
        }
    }
    /// The root of a nested collection, if it has nodes. A value of any other type has none.
    #[inline]
    pub(crate) fn root(&self) -> Option<NodeRef> {
        match *self {
            Mixed::List(root) | Mixed::Set(root) | Mixed::Dictionary(root) => root,
            _ => None,
        }
    }
    /// `get_type()`, or -1 for null.
    pub const fn data_type(&self) -> i32 {
        match self {
            Mixed::Null => -1,
            Mixed::Int(_) => data_type::INT,
            Mixed::Bool(_) => data_type::BOOL,
            Mixed::Float(_) => data_type::FLOAT,
            Mixed::Double(_) => data_type::DOUBLE,
            Mixed::String(_) => data_type::STRING,
            Mixed::Binary(_) => data_type::BINARY,
            Mixed::Timestamp(_) => data_type::TIMESTAMP,
            Mixed::Decimal(_) => data_type::DECIMAL,
            Mixed::ObjectId(_) => data_type::OBJECT_ID,
            Mixed::Uuid(_) => data_type::UUID,
            Mixed::Link(_) => data_type::LINK,
            Mixed::TypedLink(_) => data_type::TYPED_LINK,
            Mixed::TypeOfValue(_) => data_type::TYPE_OF_VALUE,
            Mixed::List(_) => data_type::LIST,
            Mixed::Set(_) => data_type::SET,
            Mixed::Dictionary(_) => data_type::DICTIONARY,
        }
    }

    #[inline]
    pub const fn is_null(&self) -> bool {
        matches!(self, Mixed::Null)
    }
    /// `is_type(data_type)`.
    #[inline]
    pub const fn is_type(&self, data_type: i32) -> bool {
        self.data_type() == data_type
    }
    /// The integer, or the key of the object of a link. It is 0 for any other type, such as null.
    #[inline]
    pub const fn int_val(&self) -> i64 {
        match *self {
            Mixed::Int(value) | Mixed::Link(value) | Mixed::TypeOfValue(value) | Mixed::TypedLink(ObjLink { key: value, .. }) => value,
            _ => 0,
        }
    }
    /// `Mixed(ObjLink)`: null unless both keys are set.
    pub const fn from_link(link: ObjLink) -> Self {
        if link.truthy() { Mixed::TypedLink(link) } else { Mixed::Null }
    }
    /// The link, for a value that is one with a table.
    pub(crate) const fn link(&self) -> ObjLink {
        self.as_link().expect("the value is a typed link")
    }
    /// `is_unresolved_link()`: a link to a tombstone.
    pub const fn is_unresolved_link(&self) -> bool {
        self.is_link() && self.int_val() <= -2
    }
    /// `is_type(type_Link, type_TypedLink)`
    pub const fn is_link(&self) -> bool {
        matches!(self, Mixed::Link(_) | Mixed::TypedLink(_))
    }
    /// The bytes of a string or a binary. A value of any other type has none.
    #[inline]
    pub fn bytes(&self) -> Option<&'a [u8]> {
        match *self {
            Mixed::String(data) | Mixed::Binary(data) => Some(data),
            _ => None,
        }
    }
    /// The same value for any lifetime.
    ///
    /// # Safety
    /// The data of a string or a binary must be readable, and not change, during `'b`.
    pub(crate) unsafe fn outliving<'b>(self) -> Mixed<'b> {
        let data = self.bytes().unwrap_or_default();
        // SAFETY: same contract.
        self.with_data_in(unsafe { slice::from_raw_parts(data.as_ptr(), data.len()) })
    }
    /// The same value with its data in `data`, if it has data.
    pub fn with_data_in<'b>(&self, data: &'b [u8]) -> Mixed<'b> {
        match *self {
            Mixed::String(_) => Mixed::String(data),
            Mixed::Binary(_) => Mixed::Binary(data),
            Mixed::Null => Mixed::Null,
            Mixed::Int(value) => Mixed::Int(value),
            Mixed::Bool(value) => Mixed::Bool(value),
            Mixed::Float(value) => Mixed::Float(value),
            Mixed::Double(value) => Mixed::Double(value),
            Mixed::Timestamp(value) => Mixed::Timestamp(value),
            Mixed::Decimal(value) => Mixed::Decimal(value),
            Mixed::ObjectId(value) => Mixed::ObjectId(value),
            Mixed::Uuid(value) => Mixed::Uuid(value),
            Mixed::Link(value) => Mixed::Link(value),
            Mixed::TypedLink(value) => Mixed::TypedLink(value),
            Mixed::TypeOfValue(value) => Mixed::TypeOfValue(value),
            Mixed::List(root) => Mixed::List(root),
            Mixed::Set(root) => Mixed::Set(root),
            Mixed::Dictionary(root) => Mixed::Dictionary(root),
        }
    }
}

#[cfg(not(test))]
const _: () = {
    use crate::abi::layout as L;
    assert!(data_type::INT == L::DataType_Int && data_type::BOOL == L::DataType_Bool);
    assert!(data_type::STRING == L::DataType_String && data_type::BINARY == L::DataType_Binary);
    assert!(data_type::TIMESTAMP == L::DataType_Timestamp && data_type::FLOAT == L::DataType_Float);
    assert!(data_type::DOUBLE == L::DataType_Double && data_type::DECIMAL == L::DataType_Decimal);
    assert!(data_type::LINK == L::DataType_Link && data_type::OBJECT_ID == L::DataType_ObjectId);
    assert!(data_type::TYPED_LINK == L::DataType_TypedLink && data_type::UUID == L::DataType_UUID);
    assert!(data_type::LIST == L::DataType_List && data_type::DICTIONARY == L::DataType_Dictionary);
    assert!(data_type::SET == L::DataType_Set && data_type::TYPE_OF_VALUE == L::DataType_TypeOfValue);
};

/// `realm::ObjLink`: an object key and its table's key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ObjLink {
    pub key: i64,
    pub table: u32,
}

impl ObjLink {
    /// `ObjKey()` and `TableKey()`: the null keys.
    const NULL_KEY: i64 = -1;
    const NULL_TABLE: u32 = 0x7fff_ffff;
    /// `ObjLink()`
    pub const NULL: ObjLink = ObjLink::new(Self::NULL_KEY, Self::NULL_TABLE);

    pub const fn new(key: i64, table: u32) -> ObjLink {
        ObjLink { key, table }
    }
    /// `explicit operator bool()`: both keys are set.
    pub const fn truthy(&self) -> bool {
        self.table != Self::NULL_TABLE && self.key != Self::NULL_KEY
    }
    /// `is_unresolved()`: the object key is a tombstone's.
    pub const fn is_unresolved(&self) -> bool {
        self.key <= -2
    }
}

/// `std::pair<TableKey, ObjKey>`: an object of any table.
#[derive(Clone, Copy)]
pub struct ObjectKeys {
    pub table: u32,
    pub object: i64,
}

impl From<ObjLink> for Mixed<'_> {
    /// `Mixed(ObjLink)`: null for a null link.
    fn from(link: ObjLink) -> Self {
        Mixed::from_link(link)
    }
}
