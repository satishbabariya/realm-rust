//! Port of `realm/table_ref.cpp`: checked table handles.
//!
//! A `TableRef` is `{ Table*, instance_version }`. It is valid while the
//! table's allocator still reports the same instance version (the version is
//! bumped when the accessor is detached or rebound). Every `table->...` in
//! realm-core goes through `operator->`, so this unit is on the path of every
//! trace. When the check fails it throws `InvalidTableRef` with the table's
//! state ("null" for a null ref).
//!
//! `ConstTableRef` and `TableRef` are trivially copyable 16-byte structs, so
//! they are returned in RAX:RDX.

use crate::abi::layout as L;
use core::sync::atomic::{AtomicU64, Ordering};

#[repr(C)]
pub struct TableRefRepr {
    m_table: *mut u8,
    m_instance_version: u64,
}
const _: () = {
    assert!(core::mem::size_of::<TableRefRepr>() == L::TableRef_SIZE);
    assert!(core::mem::offset_of!(TableRefRepr, m_table) == L::ConstTableRef_m_table);
    assert!(core::mem::offset_of!(TableRefRepr, m_instance_version) == L::ConstTableRef_m_instance_version);
};

extern "C-unwind" {
    #[link_name = "_ZN5realm10LogicErrorC2ENS_10ErrorCodes5ErrorESt17basic_string_viewIcSt11char_traitsIcEE"]
    fn logic_error_ctor(this: *mut u8, code: i32, len: usize, ptr: *const u8);
    #[link_name = "__cxa_throw"]
    fn cxa_throw(obj: *mut u8, tinfo: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}
extern "C" {
    #[link_name = "__cxa_allocate_exception"]
    fn cxa_allocate_exception(size: usize) -> *mut u8;
    #[link_name = "_ZTIN5realm15InvalidTableRefE"]
    static TYPEINFO_INVALID_TABLE_REF: u8;
    #[link_name = "_ZTVN5realm15InvalidTableRefE"]
    static VTABLE_INVALID_TABLE_REF: [*const u8; 0];
    #[link_name = "_ZN5realm15InvalidTableRefD1Ev"]
    fn invalid_table_ref_dtor(this: *mut u8);
    #[link_name = "_ZNK5realm5Table9get_stateEv"]
    fn table_get_state(this: *const u8) -> *const u8;
    fn strlen(s: *const u8) -> usize;
}

/// `Table::get_instance_version()` (inline): `m_alloc.get_instance_version()`,
/// a relaxed load of the allocator's instance versioning counter.
#[inline]
unsafe fn get_instance_version(table: *const u8) -> u64 {
    let alloc = table.add(L::Table_m_alloc);
    let counter = &*(alloc.add(L::Allocator_m_instance_versioning_counter) as *const AtomicU64);
    counter.load(Ordering::Relaxed)
}

/// `throw InvalidTableRef(cause)`
#[cold]
unsafe fn throw_invalid_table_ref(cause: *const u8) -> ! {
    let e = cxa_allocate_exception(L::InvalidTableRef_SIZE);
    // LogicError(ErrorCodes::InvalidTableRef, std::string_view(cause)), then
    // the InvalidTableRef vptr. Error paths are untraced: with panic=abort the
    // unwind aborts when it reaches a Rust frame.
    logic_error_ctor(e, L::ErrorCodes_InvalidTableRef, strlen(cause), cause);
    *(e as *mut *const u8) = (&raw const VTABLE_INVALID_TABLE_REF).cast::<u8>().wrapping_add(16);
    cxa_throw(e, &raw const TYPEINFO_INVALID_TABLE_REF, invalid_table_ref_dtor)
}

/// `static ConstTableRef ConstTableRef::unsafe_create(const Table*)`
#[export_name = "_ZN5realm13ConstTableRef13unsafe_createEPKNS_5TableE"]
pub unsafe extern "C" fn const_table_ref_unsafe_create(t: *const u8) -> TableRefRepr {
    TableRefRepr {
        m_table: t as *mut u8,
        m_instance_version: if t.is_null() { 0 } else { get_instance_version(t) },
    }
}

/// `static TableRef TableRef::unsafe_create(Table*)`
#[export_name = "_ZN5realm8TableRef13unsafe_createEPNS_5TableE"]
pub unsafe extern "C" fn table_ref_unsafe_create(t: *mut u8) -> TableRefRepr {
    TableRefRepr {
        m_table: t,
        m_instance_version: if t.is_null() { 0 } else { get_instance_version(t) },
    }
}

/// `ConstTableRef::operator bool() const noexcept`
#[export_name = "_ZNK5realm13ConstTableRefcvbEv"]
pub unsafe extern "C" fn const_table_ref_bool(this: *const TableRefRepr) -> bool {
    let r = &*this;
    !r.m_table.is_null() && get_instance_version(r.m_table) == r.m_instance_version
}

/// `void ConstTableRef::check() const`
#[export_name = "_ZNK5realm13ConstTableRef5checkEv"]
pub unsafe extern "C-unwind" fn const_table_ref_check(this: *const TableRefRepr) {
    let r = &*this;
    if r.m_table.is_null() {
        throw_invalid_table_ref(c"null".as_ptr().cast());
    }
    if get_instance_version(r.m_table) != r.m_instance_version {
        // A removed table and an expired ref can't be told apart; the C++
        // reports the table's state either way.
        throw_invalid_table_ref(table_get_state(r.m_table));
    }
}

/// `const Table& ConstTableRef::operator*() const`
#[export_name = "_ZNK5realm13ConstTableRefdeEv"]
pub unsafe extern "C-unwind" fn const_table_ref_deref(this: *const TableRefRepr) -> *const u8 {
    const_table_ref_check(this);
    (*this).m_table
}

/// `const Table* ConstTableRef::operator->() const`
#[export_name = "_ZNK5realm13ConstTableRefptEv"]
pub unsafe extern "C-unwind" fn const_table_ref_arrow(this: *const TableRefRepr) -> *const u8 {
    const_table_ref_check(this);
    (*this).m_table
}

/// `Table& TableRef::operator*() const`
#[export_name = "_ZNK5realm8TableRefdeEv"]
pub unsafe extern "C-unwind" fn table_ref_deref(this: *const TableRefRepr) -> *mut u8 {
    const_table_ref_check(this);
    (*this).m_table
}

/// `Table* TableRef::operator->() const`
#[export_name = "_ZNK5realm8TableRefptEv"]
pub unsafe extern "C-unwind" fn table_ref_arrow(this: *const TableRefRepr) -> *mut u8 {
    const_table_ref_check(this);
    (*this).m_table
}
