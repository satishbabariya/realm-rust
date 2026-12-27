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

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use crate::abi::layout as L;
use core::ffi::CStr;
use core::sync::atomic::{AtomicU64, Ordering};
use crate::exceptions::logic_error_c2 as logic_error_ctor;
use crate::table::objects::get_state as table_get_state;
pub use crate::types::TableRef;
pub use crate::types::TableRef as TableRefRepr;

extern "C" {
    #[link_name = "_ZTIN5realm15InvalidTableRefE"]
    static TYPEINFO_INVALID_TABLE_REF: u8;
    #[link_name = "_ZTVN5realm15InvalidTableRefE"]
    static VTABLE_INVALID_TABLE_REF: [*const u8; 0];
    #[link_name = "_ZN5realm15InvalidTableRefD1Ev"]
    fn invalid_table_ref_dtor(this: *mut u8);
}

/// `Table::get_instance_version()` (inline): `m_alloc.get_instance_version()`,
/// a relaxed load of the allocator's instance versioning counter.
///
/// # Safety
/// `table` must be a table accessor. It may be detached.
#[inline]
unsafe fn get_instance_version(table: *const u8) -> u64 {
    // SAFETY: the counter is an atomic member that lives as long as the accessor.
    unsafe {
        let alloc = table.add(L::Table_m_alloc);
        (*alloc.add(L::Allocator_m_instance_versioning_counter).cast::<AtomicU64>()).load(Ordering::Relaxed)
    }
}

/// `throw InvalidTableRef(cause)`
#[cold]
fn throw_invalid_table_ref(cause: &CStr) -> ! {
    // SAFETY: the storage has the size of the exception that is built in it, and the
    // typeinfo and destructor are those of its class.
    unsafe {
        let pe = crate::cxx::PendingException::new(L::InvalidTableRef_SIZE);
        let e = pe.ptr();
        // LogicError(ErrorCodes::InvalidTableRef, std::string_view(cause)), then
        // the InvalidTableRef vptr. Error paths are untraced by the traces.
        logic_error_ctor(e, L::ErrorCodes_InvalidTableRef, cause.count_bytes(), cause.as_ptr().cast());
        e.cast::<*const u8>().write((&raw const VTABLE_INVALID_TABLE_REF).cast::<u8>().wrapping_add(16));
        pe.throw(&raw const TYPEINFO_INVALID_TABLE_REF, invalid_table_ref_dtor)
    }
}

/// `static ConstTableRef ConstTableRef::unsafe_create(const Table*)`
///
/// # Safety
/// `t` must be null or a table accessor.
#[export_name = "_ZN5realm13ConstTableRef13unsafe_createEPKNS_5TableE"]
pub unsafe extern "C" fn const_table_ref_unsafe_create(t: *const u8) -> TableRef {
    // SAFETY: same contract.
    unsafe { table_ref_unsafe_create(t.cast_mut()) }
}

/// `static TableRef TableRef::unsafe_create(Table*)`
///
/// # Safety
/// As for [`const_table_ref_unsafe_create`].
#[export_name = "_ZN5realm8TableRef13unsafe_createEPNS_5TableE"]
pub unsafe extern "C" fn table_ref_unsafe_create(table: *mut u8) -> TableRef {
    // SAFETY: same contract.
    let version = if table.is_null() { 0 } else { unsafe { get_instance_version(table) } };
    TableRef { table, version }
}

/// `ConstTableRef::operator bool() const noexcept`
///
/// # Safety
/// `this` must be a table ref. Its table must be null or an accessor whose memory the
/// group still holds, even if the accessor is detached.
#[export_name = "_ZNK5realm13ConstTableRefcvbEv"]
pub unsafe extern "C" fn const_table_ref_bool(this: *const TableRef) -> bool {
    // SAFETY: same contract.
    unsafe {
        let TableRef { table, version } = *this;
        !table.is_null() && get_instance_version(table) == version
    }
}

/// `void ConstTableRef::check() const`
///
/// # Safety
/// `this` must be a table ref. Its table must be null or an accessor whose memory the
/// group still holds, even if the accessor is detached.
#[export_name = "_ZNK5realm13ConstTableRef5checkEv"]
pub unsafe extern "C-unwind" fn const_table_ref_check(this: *const TableRef) {
    // SAFETY: same contract. `get_state` returns a static string.
    unsafe {
        let TableRef { table, version } = *this;
        if table.is_null() {
            throw_invalid_table_ref(c"null");
        }
        if get_instance_version(table) != version {
            // A removed table and an expired ref can't be told apart; the C++
            // reports the table's state either way.
            throw_invalid_table_ref(CStr::from_ptr(table_get_state(Table::from_ptr(table)).cast()));
        }
    }
}

/// `const Table& ConstTableRef::operator*() const`
///
/// # Safety
/// `this` must be a table ref. Its table must be null or an accessor whose memory the
/// group still holds, even if the accessor is detached.
#[export_name = "_ZNK5realm13ConstTableRefdeEv"]
pub unsafe extern "C-unwind" fn const_table_ref_deref(this: *const TableRef) -> *const u8 {
    // SAFETY: same contract.
    unsafe { table_ref_arrow(this) } // Throws
}

/// `const Table* ConstTableRef::operator->() const`
///
/// # Safety
/// `this` must be a table ref. Its table must be null or an accessor whose memory the
/// group still holds, even if the accessor is detached.
#[export_name = "_ZNK5realm13ConstTableRefptEv"]
pub unsafe extern "C-unwind" fn const_table_ref_arrow(this: *const TableRef) -> *const u8 {
    // SAFETY: same contract.
    unsafe { table_ref_arrow(this) } // Throws
}

/// `Table& TableRef::operator*() const`
///
/// # Safety
/// `this` must be a table ref. Its table must be null or an accessor whose memory the
/// group still holds, even if the accessor is detached.
#[export_name = "_ZNK5realm8TableRefdeEv"]
pub unsafe extern "C-unwind" fn table_ref_deref(this: *const TableRef) -> *mut u8 {
    // SAFETY: same contract.
    unsafe { table_ref_arrow(this) } // Throws
}

/// `Table* TableRef::operator->() const`
///
/// # Safety
/// `this` must be a table ref. Its table must be null or an accessor whose memory the
/// group still holds, even if the accessor is detached.
#[export_name = "_ZNK5realm8TableRefptEv"]
pub unsafe extern "C-unwind" fn table_ref_arrow(this: *const TableRef) -> *mut u8 {
    // SAFETY: same contract.
    unsafe {
        const_table_ref_check(this); // Throws
        (*this).table
    }
}
