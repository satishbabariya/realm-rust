//! Small C++ value types that many units pass around, defined once.
//!
//! Each one is trivially copyable in C++. `#[repr(C)]` gives the same calling
//! convention here: 16-byte types travel in two registers, `Mixed` in memory. They
//! hold borrowed or unowned pointers: having one says nothing about whether the
//! pointer may be read. This module needs no C++, so unit tests build it.
#![forbid(unsafe_code)]

/// `realm::StringData`. A null `data` is `realm::null()`, which differs from `""`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringData {
    pub data: *const u8,
    pub size: usize,
}

/// `realm::BinaryData`. A null `data` is null, as in [`StringData`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BinaryData {
    pub data: *const u8,
    pub size: usize,
}

impl StringData {
    pub const NULL: StringData = StringData { data: core::ptr::null(), size: 0 };

    /// The address and the length of `bytes`.
    pub const fn of(bytes: &[u8]) -> StringData {
        StringData { data: bytes.as_ptr(), size: bytes.len() }
    }

    #[inline]
    pub fn is_null(self) -> bool {
        self.data.is_null()
    }
}

impl BinaryData {
    pub const NULL: BinaryData = BinaryData { data: core::ptr::null(), size: 0 };

    pub fn is_null(&self) -> bool {
        self.data.is_null()
    }
}

/// `realm::TableRef` and `realm::ConstTableRef`: the table and the allocator's
/// instance version when the ref was made. The ref is stale once they differ.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TableRef {
    pub table: *mut u8,
    pub version: u64,
}

impl TableRef {
    pub const NULL: TableRef = TableRef { table: core::ptr::null_mut(), version: 0 };
}

/// `realm::MemRef`: a node's address and its ref in the file.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemRef {
    pub addr: *mut u8,
    pub r#ref: usize,
}

/// `std::error_code`. A category is an object that starts with its vtable pointer.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ErrorCode {
    pub value: i32,
    pub category: *const *const usize,
}

/// `std::string_view`, whose libstdc++ layout puts the length first.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StringView {
    pub len: usize,
    pub data: *const u8,
}

/// `realm::Timestamp`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: i32,
    pub is_null: bool,
}

/// `realm::util::FunctionRef<Sig>`: a borrowed callable and the function that
/// calls it. The signature is erased, so only a caller that knows it may use `call`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FunctionRef {
    pub obj: *mut u8,
    pub call: *const u8,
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

/// `realm::Mixed`: the data type plus one (0 is null), then a 16-byte payload.
///
/// `_pad` is real C++ padding. It is a field so that copies keep it, because a
/// `Mixed` can be copied into memory that reaches the file.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Mixed {
    pub m_type: u32,
    pub _pad: u32,
    pub w: [u64; 2],
}

impl Mixed {
    pub const NULL: Mixed = Mixed { m_type: 0, _pad: 0, w: [0; 2] };

    pub const fn new(data_type: i32, w: [u64; 2]) -> Mixed {
        Mixed { m_type: (data_type + 1) as u32, _pad: 0, w }
    }
    pub const fn from_int(value: i64) -> Mixed {
        Mixed::new(data_type::INT, [value as u64, 0])
    }
    pub const fn from_bool(value: bool) -> Mixed {
        Mixed::new(data_type::BOOL, [value as u64, 0])
    }
    pub const fn from_double(value: f64) -> Mixed {
        Mixed::new(data_type::DOUBLE, [value.to_bits(), 0])
    }
    /// It points to `value`, but does not borrow it.
    pub fn from_text(value: &[u8]) -> Mixed {
        Mixed::new(data_type::STRING, [value.as_ptr() as u64, value.len() as u64])
    }
    /// `get_type()`, or -1 for null.
    pub const fn data_type(&self) -> i32 {
        self.m_type.wrapping_sub(1) as i32
    }

    /// The three words of the object, with the type and padding in the first.
    #[inline]
    pub const fn from_words(words: [u64; 3]) -> Mixed {
        Mixed { m_type: words[0] as u32, _pad: (words[0] >> 32) as u32, w: [words[1], words[2]] }
    }
    #[inline]
    pub const fn words(&self) -> [u64; 3] {
        [self.m_type as u64 | (self._pad as u64) << 32, self.w[0], self.w[1]]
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
    /// The integer payload, which is also the object key of a link.
    #[inline]
    pub const fn int_val(&self) -> i64 {
        self.w[0] as i64
    }
    /// `Mixed(ObjLink)`: null unless both keys are set.
    pub const fn from_link(link: ObjLink) -> Mixed {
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
        (self.is_type(data_type::TYPED_LINK) || self.is_type(data_type::LINK)) && self.int_val() <= -2
    }
    /// `is_type(type_Link, type_TypedLink)`
    pub const fn is_link(&self) -> bool {
        self.is_type(data_type::LINK) || self.is_type(data_type::TYPED_LINK)
    }
    /// The payload in memory order.
    pub fn payload_bytes(&self) -> [u8; 16] {
        (u128::from(self.w[0]) | u128::from(self.w[1]) << 64).to_le_bytes()
    }
    /// `get_string()`. A null value gives a null string.
    #[inline]
    pub const fn get_string(&self) -> StringData {
        if self.is_null() {
            StringData { data: core::ptr::null(), size: 0 }
        } else {
            StringData { data: self.w[0] as *const u8, size: self.w[1] as usize }
        }
    }
}

#[cfg(not(test))]
const _: () = {
    use crate::abi::layout as L;
    use core::mem::{offset_of, size_of};
    assert!(size_of::<StringData>() == L::StringData_SIZE);
    assert!(size_of::<BinaryData>() == L::BinaryData_SIZE);
    assert!(size_of::<MemRef>() == L::MemRef_SIZE);
    assert!(size_of::<Mixed>() == L::Mixed_SIZE && L::Mixed_m_type == 0);
    assert!(offset_of!(Mixed, w) == L::Mixed_int_val);
    assert!(data_type::INT == L::DataType_Int && data_type::BOOL == L::DataType_Bool);
    assert!(data_type::STRING == L::DataType_String && data_type::BINARY == L::DataType_Binary);
    assert!(data_type::TIMESTAMP == L::DataType_Timestamp && data_type::FLOAT == L::DataType_Float);
    assert!(data_type::DOUBLE == L::DataType_Double && data_type::DECIMAL == L::DataType_Decimal);
    assert!(data_type::LINK == L::DataType_Link && data_type::OBJECT_ID == L::DataType_ObjectId);
    assert!(data_type::TYPED_LINK == L::DataType_TypedLink && data_type::UUID == L::DataType_UUID);
    assert!(data_type::LIST == L::DataType_List && data_type::DICTIONARY == L::DataType_Dictionary);
    assert!(L::Mixed_string_val == 8 && L::Mixed_link_val == 8);
    assert!(size_of::<ErrorCode>() == 16 && size_of::<FunctionRef>() == 16);
    assert!(size_of::<StringView>() == 16 && L::StringView_len_then_ptr);
    assert!(size_of::<Timestamp>() == L::Timestamp_SIZE);
    assert!(offset_of!(Timestamp, seconds) == L::Timestamp_m_seconds);
    assert!(offset_of!(Timestamp, nanoseconds) == L::Timestamp_m_nanoseconds);
    assert!(offset_of!(Timestamp, is_null) == L::Timestamp_m_is_null);
    assert!(size_of::<TableRef>() == L::TableRef_SIZE && L::ConstTableRef_SIZE == L::TableRef_SIZE);
    assert!(offset_of!(TableRef, table) == L::ConstTableRef_m_table);
    assert!(offset_of!(TableRef, version) == L::ConstTableRef_m_instance_version);
};

/// `realm::ObjLink`: an object key and its table's key. C++ passes it in two
/// registers and leaves the 4 bytes after the table key unspecified; `_pad` keeps
/// them, so a link copied into a [`Mixed`] and back is unchanged.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjLink {
    pub key: i64,
    pub table: u32,
    pub _pad: u32,
}

impl ObjLink {
    /// `ObjKey()` and `TableKey()`: the null keys.
    const NULL_KEY: i64 = -1;
    const NULL_TABLE: u32 = 0x7fff_ffff;
    /// `ObjLink()`
    pub const NULL: ObjLink = ObjLink::new(Self::NULL_KEY, Self::NULL_TABLE);

    pub const fn new(key: i64, table: u32) -> ObjLink {
        ObjLink { key, table, _pad: 0 }
    }
    /// The payload of a `Mixed` that holds a link.
    pub const fn from_payload(w: [u64; 2]) -> ObjLink {
        ObjLink { key: w[0] as i64, table: w[1] as u32, _pad: (w[1] >> 32) as u32 }
    }
    /// The inverse of [`ObjLink::from_payload`].
    pub const fn payload(&self) -> [u64; 2] {
        [self.key as u64, self.table as u64 | ((self._pad as u64) << 32)]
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

/// `ObjLink::operator==`: the two keys, not the padding.
impl PartialEq for ObjLink {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.table == other.table
    }
}
impl Eq for ObjLink {}

/// `std::pair<TableKey, ObjKey>`: an object of any table.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ObjectKeys {
    pub table: u32,
    pub object: i64,
}
const _: () = assert!(size_of::<ObjectKeys>() == 16);

/// `CascadeState::Link`: a link that must be nullified once the cascade is done.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CascadeLink {
    pub origin_table: u32,
    pub _pad: u32,
    pub origin_col_key: i64,
    pub origin_key: i64,
    pub old_target_link: ObjLink,
}

/// `std::optional<int64_t>`. In each of these, `v` means nothing unless `engaged`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptI64 {
    pub v: i64,
    pub engaged: bool,
}

impl OptI64 {
    pub const NONE: OptI64 = OptI64 { v: 0, engaged: false };
    pub const fn some(v: i64) -> OptI64 {
        OptI64 { v, engaged: true }
    }
    pub const fn get(self) -> Option<i64> {
        if self.engaged {
            Some(self.v)
        } else {
            None
        }
    }
}

impl From<StringData> for Mixed {
    /// `Mixed(StringData)`: null for a null string.
    fn from(string: StringData) -> Self {
        if string.data.is_null() {
            Mixed::NULL
        } else {
            Mixed::new(data_type::STRING, [string.data as u64, string.size as u64])
        }
    }
}

impl From<ObjLink> for Mixed {
    /// `Mixed(ObjLink)`: null for a null link.
    fn from(link: ObjLink) -> Self {
        Mixed::from_link(link)
    }
}

/// `std::optional<Mixed>`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptMixed {
    pub v: Mixed,
    pub engaged: bool,
}
const _: () = assert!(size_of::<OptMixed>() == 32);

impl From<Option<Mixed>> for OptMixed {
    fn from(value: Option<Mixed>) -> Self {
        OptMixed { v: value.unwrap_or(Mixed::NULL), engaged: value.is_some() }
    }
}

/// `std::optional<bool>`. The payload is a `u8`: while disengaged, C++ leaves it
/// unspecified, and a `bool` other than 0 or 1 is undefined behavior in Rust.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptBool {
    pub v: u8,
    pub engaged: bool,
}

/// `std::optional<float>`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptF32 {
    pub v: f32,
    pub engaged: bool,
}

/// `std::optional<double>`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OptF64 {
    pub v: f64,
    pub engaged: bool,
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<ObjLink>() == 16 && offset_of!(ObjLink, table) == 8);
    assert!(size_of::<CascadeLink>() == 40 && offset_of!(CascadeLink, old_target_link) == 24);
    assert!(size_of::<OptI64>() == 16 && size_of::<OptBool>() == 2);
    assert!(size_of::<OptF32>() == 8 && size_of::<OptF64>() == 16);
};

/// `util::Printable`: one argument of `util::format`. It borrows what it prints.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Printable {
    kind: i32,
    _pad: u32,
    a: u64,
    b: u64,
}

/// What a `Printable` prints. The pointers are those that it was made with.
pub(crate) enum PrintableView {
    Bool(bool),
    Int(i64),
    Uint(u64),
    Double(f64),
    /// A `std::string_view`.
    Str(*const u8, usize),
    /// The data and the address of the function.
    Callback(*const u8, usize),
}

impl Printable {
    pub(crate) fn view(&self) -> Option<PrintableView> {
        Some(match self.kind {
            Self::BOOL => PrintableView::Bool(self.a != 0),
            Self::INT => PrintableView::Int(self.a as i64),
            Self::UINT => PrintableView::Uint(self.a),
            Self::DOUBLE => PrintableView::Double(f64::from_bits(self.a)),
            Self::STRING => PrintableView::Str(self.b as *const u8, self.a as usize),
            Self::CALLBACK => PrintableView::Callback(self.a as *const u8, self.b as usize),
            _ => return None,
        })
    }

    // `Printable::Type`; the layout check compares these with C++ (see db.rs).
    pub(crate) const BOOL: i32 = 0;
    pub(crate) const INT: i32 = 1;
    pub(crate) const UINT: i32 = 2;
    pub(crate) const DOUBLE: i32 = 3;
    pub(crate) const STRING: i32 = 4;
    pub(crate) const CALLBACK: i32 = 5;

    /// Storage for a C++ constructor to fill in.
    pub const EMPTY: Printable = Printable::new(0, 0, 0);

    const fn new(kind: i32, a: u64, b: u64) -> Printable {
        Printable { kind, _pad: 0, a, b }
    }
    pub const fn uint(v: u64) -> Printable {
        Self::new(Self::UINT, v, 0)
    }
    pub const fn int(v: i64) -> Printable {
        Self::new(Self::INT, v as u64, 0)
    }
    pub const fn double(v: f64) -> Printable {
        Self::new(Self::DOUBLE, v.to_bits(), 0)
    }
    /// A `std::string_view`: the length, then the pointer.
    pub fn str(data: *const u8, len: usize) -> Printable {
        Self::new(Self::STRING, len as u64, data as u64)
    }
    pub fn bytes(s: &[u8]) -> Printable {
        Self::str(s.as_ptr(), s.len())
    }
    /// `f(os, data)` prints the value; `S` is how the callback names the stream.
    pub fn callback<S>(data: *const u8, f: unsafe extern "C-unwind" fn(*mut S, *const u8)) -> Printable {
        Self::new(Self::CALLBACK, data as u64, f as usize as u64)
    }
}
