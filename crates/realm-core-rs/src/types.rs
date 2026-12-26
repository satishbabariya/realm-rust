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
