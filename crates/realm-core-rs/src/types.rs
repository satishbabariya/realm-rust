//! Small C++ value types that many units pass around, defined once.
//!
//! Each one is trivially copyable in C++ and 16 bytes, so it is passed and
//! returned in two registers; `#[repr(C)]` gives the same convention here. They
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

#[cfg(not(test))]
const _: () = {
    use crate::abi::layout as L;
    use core::mem::{offset_of, size_of};
    assert!(size_of::<StringData>() == L::StringData_SIZE);
    assert!(size_of::<BinaryData>() == L::BinaryData_SIZE);
    assert!(size_of::<MemRef>() == L::MemRef_SIZE);
    assert!(size_of::<ErrorCode>() == 16);
    assert!(size_of::<TableRef>() == L::TableRef_SIZE && L::ConstTableRef_SIZE == L::TableRef_SIZE);
    assert!(offset_of!(TableRef, table) == L::ConstTableRef_m_table);
    assert!(offset_of!(TableRef, version) == L::ConstTableRef_m_instance_version);
};
