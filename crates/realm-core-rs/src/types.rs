//! Small C++ value types that many units pass around, defined once.
//!
//! This module needs no C++, so unit tests build it.
#![deny(clippy::undocumented_unsafe_blocks)]

use core::marker::PhantomData;
use core::slice;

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

/// `realm::Timestamp`.
#[derive(Clone, Copy)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: i32,
    pub is_null: bool,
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
}

const fn is_collection(data_type: i32) -> bool {
    matches!(data_type, data_type::LIST | data_type::SET | data_type::DICTIONARY)
}

/// A value of any type, or null. The data of a string or a binary is somewhere else, such as in the file or in an argument, and
/// stays there during `'a`.
#[derive(Clone, Copy)]
pub struct Mixed<'a> {
    /// The data type plus one. 0 is null.
    m_type: u32,
    /// The value, or the address and the length of its data.
    w: [u64; 2],
    data: PhantomData<&'a [u8]>,
}

impl<'a> Mixed<'a> {
    pub const NULL: Mixed<'static> = Mixed { m_type: 0, w: [0; 2], data: PhantomData };

    /// A value that has no data elsewhere, and no nodes.
    #[inline]
    #[track_caller]
    pub const fn new(data_type: i32, w: [u64; 2]) -> Self {
        assert!(data_type != data_type::STRING && data_type != data_type::BINARY);
        assert!(!is_collection(data_type) || w[0] == 0);
        Mixed { m_type: (data_type + 1) as u32, w, data: PhantomData }
    }
    pub const fn from_int(value: i64) -> Self {
        Mixed::new(data_type::INT, [value as u64, 0])
    }
    pub const fn from_bool(value: bool) -> Self {
        Mixed::new(data_type::BOOL, [value as u64, 0])
    }
    pub const fn from_double(value: f64) -> Self {
        Mixed::new(data_type::DOUBLE, [value.to_bits(), 0])
    }
    fn with_data(data_type: i32, data: Option<&'a [u8]>) -> Self {
        data.map_or(Mixed::NULL, |data| Mixed {
            m_type: (data_type + 1) as u32,
            w: [data.as_ptr() as u64, data.len() as u64],
            data: PhantomData,
        })
    }
    /// A string, or null.
    pub fn text(text: Option<&'a [u8]>) -> Self {
        Self::with_data(data_type::STRING, text)
    }
    /// A binary, or null.
    pub fn binary(bytes: Option<&'a [u8]>) -> Self {
        Self::with_data(data_type::BINARY, bytes)
    }
    /// `Mixed(ref, type)`: a nested collection, which has no nodes if there is no root.
    pub(crate) const fn collection(data_type: i32, root: Option<NodeRef>) -> Self {
        assert!(is_collection(data_type));
        let r#ref = match root {
            Some(root) => root.0,
            None => 0,
        };
        Mixed { m_type: (data_type + 1) as u32, w: [r#ref as u64, 0], data: PhantomData }
    }
    /// The root of a nested collection, if it has nodes. A value of any other type has none.
    #[inline]
    pub(crate) fn root(&self) -> Option<NodeRef> {
        // SAFETY: only `collection` stores a ref, which is that of a node.
        is_collection(self.data_type()).then(|| unsafe { NodeRef::if_ref(self.w[0] as usize) }).flatten()
    }
    /// `get_type()`, or -1 for null.
    pub const fn data_type(&self) -> i32 {
        self.m_type.wrapping_sub(1) as i32
    }

    #[inline]
    pub const fn is_null(&self) -> bool {
        self.m_type == 0
    }
    /// `is_type(data_type)`.
    #[inline]
    pub const fn is_type(&self, data_type: i32) -> bool {
        self.m_type == (data_type + 1) as u32
    }
    const fn has_data(&self) -> bool {
        self.is_type(data_type::STRING) || self.is_type(data_type::BINARY)
    }
    /// The value as two words. They mean nothing for a string or a binary.
    #[inline]
    pub const fn payload(&self) -> [u64; 2] {
        self.w
    }
    /// The integer payload, which is also the object key of a link.
    #[inline]
    pub const fn int_val(&self) -> i64 {
        self.w[0] as i64
    }
    /// `Mixed(ObjLink)`: null unless both keys are set.
    pub const fn from_link(link: ObjLink) -> Self {
        if link.truthy() {
            Mixed::new(data_type::TYPED_LINK, link.payload())
        } else {
            Mixed::NULL
        }
    }
    /// `get_link()`, for a typed link.
    pub const fn link(&self) -> ObjLink {
        ObjLink::from_payload(self.w)
    }
    /// `is_unresolved_link()`: a link to a tombstone.
    pub const fn is_unresolved_link(&self) -> bool {
        self.is_link() && self.int_val() <= -2
    }
    /// `is_type(type_Link, type_TypedLink)`
    pub const fn is_link(&self) -> bool {
        self.is_type(data_type::LINK) || self.is_type(data_type::TYPED_LINK)
    }
    /// The payload in memory order.
    pub fn payload_bytes(&self) -> [u8; 16] {
        (u128::from(self.w[0]) | u128::from(self.w[1]) << 64).to_le_bytes()
    }
    /// The bytes of a string or a binary. A value of any other type has none.
    #[inline]
    pub fn bytes(&self) -> Option<&'a [u8]> {
        // SAFETY: the address and the length are those of a slice for `'a`.
        self.has_data().then(|| unsafe { slice::from_raw_parts(self.w[0] as *const u8, self.w[1] as usize) })
    }
    /// The same value for any lifetime.
    ///
    /// # Safety
    /// The data of a string or a binary must be readable, and not change, during `'b`.
    pub(crate) unsafe fn outliving<'b>(self) -> Mixed<'b> {
        Mixed { m_type: self.m_type, w: self.w, data: PhantomData }
    }
    /// The same value with its data in `data`, if it has data.
    pub fn with_data_in<'b>(&self, data: &'b [u8]) -> Mixed<'b> {
        if self.has_data() {
            Mixed::with_data(self.data_type(), Some(data))
        } else {
            Mixed { m_type: self.m_type, w: self.w, data: PhantomData }
        }
    }
    /// A value whose bytes are `bytes`, at most 16.
    pub(crate) fn from_bytes(data_type: i32, bytes: &[u8]) -> Self {
        let mut payload = [0; 16];
        payload[..bytes.len()].copy_from_slice(bytes);
        let value = u128::from_le_bytes(payload);
        Mixed::new(data_type, [value as u64, (value >> 64) as u64])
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
    /// The payload of a `Mixed` that holds a link.
    pub const fn from_payload(w: [u64; 2]) -> ObjLink {
        ObjLink { key: w[0] as i64, table: w[1] as u32 }
    }
    /// The inverse of [`ObjLink::from_payload`].
    pub const fn payload(&self) -> [u64; 2] {
        [self.key as u64, self.table as u64]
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
