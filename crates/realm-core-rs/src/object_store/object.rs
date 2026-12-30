//! Port of `object-store/object.cpp`: `realm::Object` (construction, copy,
//! move, `freeze`, the attachment and setter checks,
//! `add_notification_callback`), the `CreatePolicy` constants and the six
//! object-store exception classes the file defines.
//!
//! `Object` is 0x68 bytes: `shared_ptr<Realm> m_realm` (0), `Obj m_obj`
//! (0x10, trivially copyable), `const ObjectSchema* m_object_schema` (0x50)
//! and `CollectionNotifier::Handle<ObjectNotifier> m_notifier` (0x58, a
//! `shared_ptr` whose copy is null and whose reset first unregisters the
//! notifier).
//!
//! The vtables and typeinfo of the exception classes and of
//! `_Sp_counted_ptr_inplace<ObjectNotifier>` are copied from the oracle object
//! in `object_rtti.s`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use crate::cxx::{operator_delete, operator_new, StdStringObj};
use crate::db::{format_into, p_string, sp_add_ref, sp_release};
use crate::exceptions::{exception_d2, logic_error_c2};
use crate::obj::Obj;
use crate::shared_ptr::SharedPtr;
use crate::serializer::{s_append, s_bytes, s_init_empty, string_reserve};
use crate::transaction::{group_get_table, TableRef};
use crate::unicode::{std_string_dispose, std_string_from_bytes};
use crate::obj::is_valid as obj_is_valid;
use crate::object_store::collection_notifications::notification_token_ctor;
use crate::object_store::collection_notifier::{
    collection_notifier_add_callback, collection_notifier_unregister,
};
use crate::object_store::object_schema::property_for_name_const as object_schema_property_for_name;
use crate::object_store::schema::{
    schema_find_key_const as schema_find_key, schema_find_name_const as schema_find_name,
};
use crate::object_store::shared_realm::{
    audit_context as realm_audit_context, is_frozen as realm_is_frozen,
    read_group as realm_read_group, transaction as realm_transaction,
    verify_in_write as realm_verify_in_write, verify_thread as realm_verify_thread,
};
use crate::table::objects::set_primary_key_column as table_set_primary_key_column;
use crate::table_ref::{const_table_ref_bool as tref_bool, table_ref_arrow};
use crate::object_store::shared_realm::coordinator::notify::register_notifier as realm_coordinator_register_notifier;
use crate::object_store::shared_realm::read_transaction_version as realm_read_transaction_version;
use crate::table::objects::get_name as table_get_name;

core::arch::global_asm!(include_str!("object_rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

const REALM: usize = 0x00;
const OBJ: usize = 0x10;
const SCHEMA: usize = 0x50;
const NOTIFIER: usize = 0x58;
const OBJECT_SIZE: usize = 0x68;
const _: () = assert!(NOTIFIER + 16 == OBJECT_SIZE && OBJ + core::mem::size_of::<Obj>() == SCHEMA);

/// `Realm::m_schema` (`Schema`, a `std::vector<ObjectSchema>`).
const REALM_SCHEMA: usize = 0x1b0;
/// `Realm::m_in_migration`, read by the inline `is_in_migration()`.
const REALM_IN_MIGRATION: usize = 0x200;
/// `Property::is_primary`.
const PROPERTY_IS_PRIMARY: usize = 0x88;
/// `ObjectSchema::table_key`.
const OBJECT_SCHEMA_TABLE_KEY: usize = 0x70;
/// `AuditInterface::record_read` vtable slot (byte offset).
const AUDIT_RECORD_READ: usize = 0x18;
/// `ColKey()`.
const NULL_COL_KEY: i64 = 0x7fff_ffff_ffff_ffff;

/// `sizeof(_Sp_counted_ptr_inplace<ObjectNotifier>)`: the 16-byte control
/// block header and the 584-byte notifier.
const NOTIFIER_BLOCK: usize = 0x258;
/// `_Sp_counted_base` with use and weak counts both 1.
const SP_COUNTS_ONE: u64 = 0x1_0000_0001;

/// Exception sizes: `LogicError` (16 bytes) plus one or two `std::string`s.
const EXC1_SIZE: usize = 0x30;
const EXC2_SIZE: usize = 0x50;
const EXC_STR1: usize = 0x10;
const EXC_STR2: usize = 0x30;

use crate::types::StringData as StrRet;

pub(super) use crate::object_store::shared_realm::VersionId;
const _: () = assert!(core::mem::size_of::<StrRet>() == 16);
const _: () = assert!(core::mem::size_of::<VersionId>() == 16);

#[allow(improper_ctypes, clashing_extern_declarations)]
extern "C-unwind" {
    #[link_name = "_ZSt19__throw_logic_errorPKc"]
    fn throw_logic_error(what: *const u8) -> !;
    fn __cxa_allocate_exception(size: usize) -> *mut u8;
    fn __cxa_throw(obj: *mut u8, ti: *const u8, dtor: unsafe extern "C" fn(*mut u8)) -> !;
}
extern "C" {
    fn __cxa_free_exception(p: *mut u8);
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static VT_SP_NOTIFIER: [*const u8; 7];
    #[link_name = "_ZTVN5realm26InvalidatedObjectExceptionE"]
    static VT_INVALIDATED: [*const u8; 5];
    #[link_name = "_ZTVN5realm24InvalidPropertyExceptionE"]
    static VT_INVALID_PROPERTY: [*const u8; 5];
    #[link_name = "_ZTVN5realm29MissingPropertyValueExceptionE"]
    static VT_MISSING_VALUE: [*const u8; 5];
    #[link_name = "_ZTVN5realm26MissingPrimaryKeyExceptionE"]
    static VT_MISSING_PK: [*const u8; 5];
    #[link_name = "_ZTVN5realm25ReadOnlyPropertyExceptionE"]
    static VT_READ_ONLY: [*const u8; 5];
    #[link_name = "_ZTVN5realm25ModifyPrimaryKeyExceptionE"]
    static VT_MODIFY_PK: [*const u8; 5];
    #[link_name = "_ZTIN5realm26InvalidatedObjectExceptionE"]
    static TI_INVALIDATED: u8;
    #[link_name = "_ZTIN5realm26MissingPrimaryKeyExceptionE"]
    static TI_MISSING_PK: u8;
    #[link_name = "_ZTIN5realm24InvalidPropertyExceptionE"]
    static TI_INVALID_PROPERTY: u8;
    #[link_name = "_ZTIN5realm25ModifyPrimaryKeyExceptionE"]
    static TI_MODIFY_PK: u8;
}

/// The address of the field at byte offset `off` of `p`. Computing it is
/// safe; dereferencing it needs `p` to point to a live object with that field.
#[inline]
fn f<T>(p: *const u8, off: usize) -> *mut T {
    p.wrapping_add(off) as *mut T
}

/// The vptr value for a vtable: past offset-to-top and typeinfo.
///
/// # Safety
///
/// `this` points to writable, aligned storage for an exception object of
/// the class whose vtable is `vt`.
unsafe fn set_vptr(this: *mut u8, vt: *const [*const u8; 5]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = (vt as *const u8).add(16);
    }
}

// ---------------------------------------------------------------------------
// CreatePolicy
// ---------------------------------------------------------------------------

// `bool create : 1, copy : 1, update : 1, diff : 1`, one byte each.
#[export_name = "_ZN5realm12CreatePolicy4SkipE"]
pub static mut CREATE_POLICY_SKIP: u8 = 0b0000;
#[export_name = "_ZN5realm12CreatePolicy11ForceCreateE"]
pub static mut CREATE_POLICY_FORCE_CREATE: u8 = 0b0011;
#[export_name = "_ZN5realm12CreatePolicy9UpdateAllE"]
pub static mut CREATE_POLICY_UPDATE_ALL: u8 = 0b0111;
#[export_name = "_ZN5realm12CreatePolicy14UpdateModifiedE"]
pub static mut CREATE_POLICY_UPDATE_MODIFIED: u8 = 0b1111;
#[export_name = "_ZN5realm12CreatePolicy7SetLinkE"]
pub static mut CREATE_POLICY_SET_LINK: u8 = 0b0001;

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// Runs `f` if dropped while armed: cleanup of a partly built object while
/// an exception unwinds out of its constructor.
pub(super) struct OnUnwind<F: FnMut()>(pub(super) F);
impl<F: FnMut()> Drop for OnUnwind<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

/// `LogicError(code, util::format(fmt, a, b))`: the formatted temporary is
/// destroyed after the base is built (and if building it throws).
///
/// # Safety
///
/// `this` points to the exception object being built or destroyed.
unsafe fn logic_error_formatted(this: *mut u8, code: i32, fmt: &core::ffi::CStr, args: &[*const u8]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut msg = StdStringObj::new();
        let values: [crate::db::Printable; 2] = [p_string(args[0]), p_string(*args.get(1).unwrap_or(&args[0]))];
        format_into(msg.ptr(), fmt, &values[..args.len()]);
        msg.constructed(std_string_dispose);
        let m = s_bytes(msg.ptr());
        logic_error_c2(this, code, m.len(), m.as_ptr());
        msg.destroy();
    }
}

/// The `LogicError` part's destructor (`~LogicError()`).
///
/// # Safety
///
/// `this` points to the exception object being built or destroyed.
unsafe fn logic_error_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        exception_d2(this)
    }
}

/// Copy-constructs the `const std::string` members after the base: on unwind
/// the members already built and then the base are destroyed.
///
/// # Safety
///
/// `this` points to the exception object being built or destroyed.
unsafe fn copy_members(this: *mut u8, members: &[*const u8]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let base = OnUnwind(|| logic_error_d2(this));
        std_string_from_bytes(this.add(EXC_STR1), s_bytes(members[0]));
        if let Some(&second) = members.get(1) {
            let first = OnUnwind(|| std_string_dispose(this.add(EXC_STR1)));
            std_string_from_bytes(this.add(EXC_STR2), s_bytes(second));
            core::mem::forget(first);
        }
        core::mem::forget(base);
    }
}

/// # Safety
///
/// `this` points to the exception object being built or destroyed. `vt` is the class's vtable.
unsafe fn exc1_d2(this: *mut u8, vt: *const [*const u8; 5]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, vt);
        std_string_dispose(this.add(EXC_STR1));
        logic_error_d2(this);
    }
}

/// # Safety
///
/// `this` points to the exception object being built or destroyed. `vt` is the class's vtable.
unsafe fn exc2_d2(this: *mut u8, vt: *const [*const u8; 5]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, vt);
        std_string_dispose(this.add(EXC_STR2));
        std_string_dispose(this.add(EXC_STR1));
        logic_error_d2(this);
    }
}

const INVALIDATED_OBJECT: i32 = 0x7da;
const READ_ONLY_PROPERTY: i32 = 0xbbb;
const MISSING_PROPERTY_VALUE: i32 = 0xbbc;
const MISSING_PRIMARY_KEY: i32 = 0xbbd;
const MODIFY_PRIMARY_KEY: i32 = 0xbbf;
const INVALID_PROPERTY: i32 = 0xbc1;

/// `InvalidatedObjectException(object_type)`: the message is built with the
/// inline `operator+` chain. `"Accessing object of type " + object_type`
/// reserves `25 + size` (at least 30) and appends both parts; appending
/// `" which has been invalidated or deleted"` then grows it through
/// `_M_mutate` when it does not fit.
///
/// # Safety
///
/// `this` points to the exception object being built or destroyed. `object_type` points to a live `std::string`.
unsafe fn invalidated_object_ctor(this: *mut u8, object_type: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        const PREFIX: &[u8] = b"Accessing object of type ";
        const SUFFIX: &[u8] = b" which has been invalidated or deleted";
        let ty = s_bytes(object_type);
        let mut msg = StdStringObj::new();
        s_init_empty(msg.ptr());
        msg.constructed(std_string_dispose);
        string_reserve(msg.ptr(), PREFIX.len() + ty.len());
        s_append(msg.ptr(), PREFIX);
        s_append(msg.ptr(), ty);
        s_append(msg.ptr(), SUFFIX);
        // The rvalue result is moved into the argument temporary (no allocation).
        let m = s_bytes(msg.ptr());
        logic_error_c2(this, INVALIDATED_OBJECT, m.len(), m.as_ptr());
        msg.destroy();
        set_vptr(this, &raw const VT_INVALIDATED);
        copy_members(this, &[object_type]);
    }
}

macro_rules! exception_exports {
    ($c1:literal, $c2:literal, $d0:literal, $d1:literal, $d2:literal, $vt:ident, $size:expr,
     fn $ctor:ident($this:ident, $($arg:ident),*) $body:block, $dtor:ident) => {
        /// The exception's constructor body.
        ///
        /// # Safety
        /// The first argument is storage for the exception; the others point
        /// to live `std::string`s.
        unsafe fn $ctor($this: *mut u8, $($arg: *const u8),*) {
            // SAFETY: the caller guarantees the storage and the strings.
            unsafe { $body }
        }

        const _: () = {
            /// # Safety
            /// As the constructor body.
            #[export_name = $c1]
            pub unsafe extern "C-unwind" fn c1(this: *mut u8, $($arg: *const u8),*) {
                // SAFETY: same contract.
                unsafe { $ctor(this, $($arg),*) }
            }
            /// # Safety
            /// As the constructor body.
            #[export_name = $c2]
            pub unsafe extern "C-unwind" fn c2(this: *mut u8, $($arg: *const u8),*) {
                // SAFETY: same contract.
                unsafe { $ctor(this, $($arg),*) }
            }
            /// # Safety
            /// `this` points to a live exception of this class, not used again.
            #[export_name = $d2]
            pub unsafe extern "C" fn d2(this: *mut u8) {
                // SAFETY: the caller guarantees `this`.
                unsafe { $dtor(this, &raw const $vt) }
            }
            /// # Safety
            /// As `d2`.
            #[export_name = $d1]
            pub unsafe extern "C" fn d1(this: *mut u8) {
                // SAFETY: the caller guarantees `this`.
                unsafe { $dtor(this, &raw const $vt) }
            }
            /// # Safety
            /// `this` points to a live heap exception of this class, not used
            /// again.
            #[export_name = $d0]
            pub unsafe extern "C" fn d0(this: *mut u8) {
                // SAFETY: the caller guarantees `this`; `$size` is its size.
                unsafe {
                    $dtor(this, &raw const $vt);
                    operator_delete(this, $size);
                }
            }
        };
    };
}

exception_exports!(
    "_ZN5realm26InvalidatedObjectExceptionC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
    "_ZN5realm26InvalidatedObjectExceptionC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
    "_ZN5realm26InvalidatedObjectExceptionD0Ev",
    "_ZN5realm26InvalidatedObjectExceptionD1Ev",
    "_ZN5realm26InvalidatedObjectExceptionD2Ev",
    VT_INVALIDATED, EXC1_SIZE,
    fn invalidated_ctor(this, object_type) {
        invalidated_object_ctor(this, object_type)
    },
    exc1_d2
);

exception_exports!(
    "_ZN5realm24InvalidPropertyExceptionC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm24InvalidPropertyExceptionC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm24InvalidPropertyExceptionD0Ev",
    "_ZN5realm24InvalidPropertyExceptionD1Ev",
    "_ZN5realm24InvalidPropertyExceptionD2Ev",
    VT_INVALID_PROPERTY, EXC2_SIZE,
    fn invalid_property_ctor(this, object_type, property_name) {
        logic_error_formatted(this, INVALID_PROPERTY, c"Property '%1.%2' does not exist", &[object_type, property_name]);
        set_vptr(this, &raw const VT_INVALID_PROPERTY);
        copy_members(this, &[object_type, property_name]);
    },
    exc2_d2
);

exception_exports!(
    "_ZN5realm29MissingPropertyValueExceptionC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm29MissingPropertyValueExceptionC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm29MissingPropertyValueExceptionD0Ev",
    "_ZN5realm29MissingPropertyValueExceptionD1Ev",
    "_ZN5realm29MissingPropertyValueExceptionD2Ev",
    VT_MISSING_VALUE, EXC2_SIZE,
    fn missing_property_value_ctor(this, object_type, property_name) {
        logic_error_formatted(this, MISSING_PROPERTY_VALUE, c"Missing value for property '%1.%2'", &[object_type, property_name]);
        set_vptr(this, &raw const VT_MISSING_VALUE);
        copy_members(this, &[object_type, property_name]);
    },
    exc2_d2
);

exception_exports!(
    "_ZN5realm26MissingPrimaryKeyExceptionC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
    "_ZN5realm26MissingPrimaryKeyExceptionC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEE",
    "_ZN5realm26MissingPrimaryKeyExceptionD0Ev",
    "_ZN5realm26MissingPrimaryKeyExceptionD1Ev",
    "_ZN5realm26MissingPrimaryKeyExceptionD2Ev",
    VT_MISSING_PK, EXC1_SIZE,
    fn missing_primary_key_ctor(this, object_type) {
        logic_error_formatted(this, MISSING_PRIMARY_KEY, c"'%1' does not have a primary key defined", &[object_type]);
        set_vptr(this, &raw const VT_MISSING_PK);
        copy_members(this, &[object_type]);
    },
    exc1_d2
);

exception_exports!(
    "_ZN5realm25ReadOnlyPropertyExceptionC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm25ReadOnlyPropertyExceptionC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm25ReadOnlyPropertyExceptionD0Ev",
    "_ZN5realm25ReadOnlyPropertyExceptionD1Ev",
    "_ZN5realm25ReadOnlyPropertyExceptionD2Ev",
    VT_READ_ONLY, EXC2_SIZE,
    fn read_only_property_ctor(this, object_type, property_name) {
        logic_error_formatted(this, READ_ONLY_PROPERTY, c"Cannot modify read-only property '%1.%2'", &[object_type, property_name]);
        set_vptr(this, &raw const VT_READ_ONLY);
        copy_members(this, &[object_type, property_name]);
    },
    exc2_d2
);

exception_exports!(
    "_ZN5realm25ModifyPrimaryKeyExceptionC1ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm25ModifyPrimaryKeyExceptionC2ERKNSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEES8_",
    "_ZN5realm25ModifyPrimaryKeyExceptionD0Ev",
    "_ZN5realm25ModifyPrimaryKeyExceptionD1Ev",
    "_ZN5realm25ModifyPrimaryKeyExceptionD2Ev",
    VT_MODIFY_PK, EXC2_SIZE,
    fn modify_primary_key_ctor(this, object_type, property_name) {
        logic_error_formatted(this, MODIFY_PRIMARY_KEY, c"Cannot modify primary key after creation: '%1.%2'", &[object_type, property_name]);
        set_vptr(this, &raw const VT_MODIFY_PK);
        copy_members(this, &[object_type, property_name]);
    },
    exc2_d2
);

/// `throw MissingPrimaryKeyException(object_type)` (`object_type` is a
/// `const std::string*`).
///
/// # Safety
/// `object_type` points to a live `std::string`. The caller's frames must be
/// unwind-safe (`C-unwind`), because this throws a C++ exception.
pub(crate) unsafe fn throw_missing_primary_key(object_type: *const u8) -> ! {
    // SAFETY: allocating an exception object has no precondition; the guard
    // frees it if the constructor throws.
    let e = ExceptionAlloc(unsafe { __cxa_allocate_exception(EXC1_SIZE) });
    // SAFETY: e.0 is EXC1_SIZE bytes of fresh exception storage and
    // object_type is a live std::string (caller contract).
    unsafe { missing_primary_key_ctor(e.0, object_type) };
    let p = e.0;
    core::mem::forget(e);
    /// # Safety
    ///
    /// `p` points to the constructed exception, not used again.
    unsafe extern "C" fn dtor(p: *mut u8) {
        // SAFETY: the runtime calls this once on the constructed exception.
        unsafe { exc1_d2(p, &raw const VT_MISSING_PK) }
    }
    // SAFETY: p is a constructed MissingPrimaryKeyException; TI and dtor match it.
    unsafe { __cxa_throw(p, &raw const TI_MISSING_PK, dtor) }
}

/// Frees an allocated, unconstructed exception object if dropped.
struct ExceptionAlloc(*mut u8);
impl Drop for ExceptionAlloc {
    fn drop(&mut self) {
        // SAFETY: armed while the allocated exception is not yet thrown.
        unsafe { __cxa_free_exception(self.0) }
    }
}

/// `throw InvalidatedObjectException(m_object_schema->name)`.
///
/// # Safety
///
/// `this` points to a live `Object`.
unsafe fn throw_invalidated(this: *const u8) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let e = ExceptionAlloc(__cxa_allocate_exception(EXC1_SIZE));
        invalidated_object_ctor(e.0, *f::<*const u8>(this, SCHEMA));
        let p = e.0;
        core::mem::forget(e);
        /// The thrown exception's destructor.
        ///
        /// # Safety
        /// `p` points to the constructed exception, not used again.
        unsafe extern "C" fn dtor(p: *mut u8) {
            // SAFETY: the runtime calls this once on the constructed exception.
            unsafe { exc1_d2(p, &raw const VT_INVALIDATED) }
        }
        __cxa_throw(p, &raw const TI_INVALIDATED, dtor)
    }
}

// ---------------------------------------------------------------------------
// shared_ptr / Handle helpers
// ---------------------------------------------------------------------------

/// `shared_ptr` copy construction into `dst` (`[ptr, ctrl]`).
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to a live `shared_ptr`.
pub(super) unsafe fn sp_copy(dst: *mut [usize; 2], src: *const [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *src;
        *dst = [p, c];
        if c != 0 {
            sp_add_ref(c as *mut u8);
        }
    }
}

/// `~shared_ptr()`.
///
/// # Safety
///
/// `sp` points to a live `shared_ptr`, not used again.
pub(super) unsafe fn sp_destroy(sp: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let c = (*sp)[1];
        if c != 0 {
            sp_release(c as *mut u8);
        }
    }
}

/// `shared_ptr::operator=(const shared_ptr&)`: the new control block gains a
/// reference before the old one loses its.
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to a live `shared_ptr`.
pub(super) unsafe fn sp_copy_assign(dst: *mut [usize; 2], src: *const [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *src;
        (*dst)[0] = p;
        let old = (*dst)[1];
        if c != old {
            if c != 0 {
                sp_add_ref(c as *mut u8);
            }
            if old != 0 {
                sp_release(old as *mut u8);
            }
            (*dst)[1] = c;
        }
    }
}

/// `shared_ptr::operator=(shared_ptr&&)`: take the source, then release the
/// old control block.
///
/// # Safety
///
/// `dst` points to a `shared_ptr` slot. `src` points to a live `shared_ptr`.
pub(super) unsafe fn sp_move_assign(dst: *mut [usize; 2], src: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let [p, c] = *src;
        *src = [0, 0];
        let old = (*dst)[1];
        *dst = [p, c];
        if old != 0 {
            sp_release(old as *mut u8);
        }
    }
}

/// `Handle::reset()`: unregister the notifier, then drop the reference.
///
/// # Safety
///
/// `h` points to a live notifier `Handle`.
pub(super) unsafe fn handle_reset(h: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if (*h)[0] != 0 {
            collection_notifier_unregister((*h)[0] as *mut u8);
            let c = (*h)[1];
            *h = [0, 0];
            if c != 0 {
                sp_release(c as *mut u8);
            }
        }
    }
}

/// `~Handle()`: `reset()`, then the `shared_ptr` destructor (now null).
///
/// # Safety
///
/// `h` points to a live notifier `Handle`.
pub(super) unsafe fn handle_destroy(h: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handle_reset(h);
        sp_destroy(h);
    }
}

/// `CollectionNotifier::Handle<T>`: the notifier of an accessor. It is unregistered when dropped.
pub(super) struct NotifierHandle(SharedPtr);

impl NotifierHandle {
    pub(super) const fn null() -> Self {
        NotifierHandle(SharedPtr::null())
    }

    pub(super) fn get(&self) -> *mut u8 {
        self.0.get()
    }

    /// The handle as C++ has it.
    pub(super) fn as_raw(&mut self) -> *mut [usize; 2] {
        self.0 .0.as_mut_ptr().cast()
    }

    pub(super) fn reset(&mut self) {
        // SAFETY: the pointer is null or a notifier.
        unsafe { handle_reset(self.as_raw()) }
    }

    /// Replaces the notifier.
    ///
    /// # Safety
    /// `notifier` must be a `CollectionNotifier`.
    pub(super) unsafe fn set(&mut self, notifier: SharedPtr) {
        self.reset();
        self.0 = notifier;
    }
}

impl Drop for NotifierHandle {
    fn drop(&mut self) {
        self.reset();
    }
}

/// # Safety
///
/// `this` points to a live `Object`.
unsafe fn realm(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(this, REALM)
    }
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

/// Destroys a partly built `Object` (its handle, then its realm) if an
/// exception unwinds out of the audit hook.
struct Partial(*mut u8);
impl Drop for Partial {
    fn drop(&mut self) {
        // SAFETY: armed while the realm and notifier members are built.
        unsafe {
            handle_destroy(f(self.0, NOTIFIER));
            sp_destroy(f(self.0, REALM));
        }
    }
}

/// The members after `m_realm`, then the audit hook:
/// `audit->record_read(read_transaction_version(), m_obj, parent, col)`.
///
/// # Safety
///
/// `this` points to a live `Object`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`. `parent` points to a live `Obj`.
unsafe fn finish_construct(this: *mut u8, s: *const u8, o: *const u8, parent: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::copy_nonoverlapping(o, this.add(OBJ), core::mem::size_of::<Obj>());
        *f::<*const u8>(this, SCHEMA) = s;
        *f::<[usize; 2]>(this, NOTIFIER) = [0, 0];
        let guard = Partial(this);
        let audit = realm_audit_context(realm(this));
        if !audit.is_null() {
            let record_read: unsafe extern "C-unwind" fn(*mut u8, u64, u64, *const u8, *const u8, i64) =
                core::mem::transmute(*(*(audit as *const *const *const u8)).add(AUDIT_RECORD_READ / 8));
            let v = realm_read_transaction_version(realm(this));
            record_read(audit, v.version, v.index, this.add(OBJ), parent, col);
        }
        core::mem::forget(guard);
    }
}

/// `Object(std::shared_ptr<Realm> r, const ObjectSchema*, const Obj&, const Obj& parent, ColKey)`:
/// `r` is moved into `m_realm`.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`. `parent` points to a live `Obj`.
unsafe fn construct_moving(this: *mut u8, r: *mut [usize; 2], s: *const u8, o: *const u8, parent: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<[usize; 2]>(this, REALM) = *r;
        *r = [0, 0];
        finish_construct(this, s, o, parent, col);
    }
}

/// The delegating constructors that take `const std::shared_ptr<Realm>&`
/// and inline the target: `m_realm` is a copy.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`. `parent` points to a live `Obj`.
unsafe fn construct_copying(this: *mut u8, r: *const [usize; 2], s: *const u8, o: *const u8, parent: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_copy(f(this, REALM), r);
        finish_construct(this, s, o, parent, col);
    }
}

/// The out-of-line delegation used by the template constructors: a
/// `shared_ptr` temporary is copied, passed by value and destroyed after.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`.
unsafe fn construct_via_temp(this: *mut u8, r: *const [usize; 2], s: *const u8, o: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        struct Temp([usize; 2]);
        impl Drop for Temp {
            fn drop(&mut self) {
                // SAFETY: the guard owns this `shared_ptr` copy.
                unsafe { sp_destroy(&mut self.0) }
            }
        }
        let mut tmp = Temp([0, 0]);
        sp_copy(&mut tmp.0, r);
        let parent = Obj::null();
        construct_moving(this, &mut tmp.0, s, o, &parent as *const Obj as *const u8, NULL_COL_KEY);
    }
}

/// # Safety
///
/// `this` is `Object` storage.
unsafe fn object_default(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<[usize; 2]>(this, REALM) = [0, 0];
        *f::<Obj>(this, OBJ) = Obj::null();
        // `m_object_schema` has no initializer and is left as it is.
        *f::<[usize; 2]>(this, NOTIFIER) = [0, 0];
    }
}

/// # Safety
///
/// `this` is `Object` storage.
#[export_name = "_ZN5realm6ObjectC2Ev"]
pub unsafe extern "C" fn object_c2_default(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_default(this)
    }
}
/// # Safety
///
/// `this` is `Object` storage.
#[export_name = "_ZN5realm6ObjectC1Ev"]
pub unsafe extern "C" fn object_c1_default(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_default(this)
    }
}

/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`. `parent` points to a live `Obj`.
#[export_name = "_ZN5realm6ObjectC2ESt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaERKNS_3ObjES9_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn object_c2_base(this: *mut u8, r: *mut [usize; 2], s: *const u8, o: *const u8, parent: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_moving(this, r, s, o, parent, col)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`. `parent` points to a live `Obj`.
#[export_name = "_ZN5realm6ObjectC1ESt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaERKNS_3ObjES9_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn object_c1_base(this: *mut u8, r: *mut [usize; 2], s: *const u8, o: *const u8, parent: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_moving(this, r, s, o, parent, col)
    }
}

/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`. `parent` points to a live `Obj`.
#[export_name = "_ZN5realm6ObjectC2ERKSt10shared_ptrINS_5RealmEERKNS_12ObjectSchemaERKNS_3ObjESB_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn object_c2_schema_ref(this: *mut u8, r: *const [usize; 2], s: *const u8, o: *const u8, parent: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_copying(this, r, s, o, parent, col)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`. `o` points to a live `Obj`. `parent` points to a live `Obj`.
#[export_name = "_ZN5realm6ObjectC1ERKSt10shared_ptrINS_5RealmEERKNS_12ObjectSchemaERKNS_3ObjESB_NS_6ColKeyE"]
pub unsafe extern "C-unwind" fn object_c1_schema_ref(this: *mut u8, r: *const [usize; 2], s: *const u8, o: *const u8, parent: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_copying(this, r, s, o, parent, col)
    }
}

/// `find_object_schema(Realm&, const Obj&)`: null for a detached table,
/// otherwise the schema entry for the table's class name (the asserts are
/// compiled out).
///
/// # Safety
///
/// `r` points to a live `Realm`. `o` points to a live `Obj`.
unsafe fn find_object_schema_for_obj(r: *const u8, o: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let table = *(o as *const TableRef);
        if !tref_bool((&raw const table).cast()) {
            return core::ptr::null();
        }
        let name = table_get_name(Table::from_ptr(table_ref_arrow((&raw const table).cast())));
        let ty = crate::object_store::object_store::object_type_for_table_name(crate::types::StringData { data: name.data, size: name.size });
        schema_find_name(r.add(REALM_SCHEMA), ty.data, ty.size)
    }
}

/// `Object(const std::shared_ptr<Realm>&, const Obj&)`.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `o` points to a live `Obj`.
unsafe fn construct_from_obj(this: *mut u8, r: *const [usize; 2], o: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = find_object_schema_for_obj((*r)[0] as *const u8, o);
        let parent = Obj::null();
        construct_copying(this, r, s, o, &parent as *const Obj as *const u8, NULL_COL_KEY);
    }
}

/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `o` points to a live `Obj`.
#[export_name = "_ZN5realm6ObjectC2ERKSt10shared_ptrINS_5RealmEERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn object_c2_obj(this: *mut u8, r: *const [usize; 2], o: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_obj(this, r, o)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `o` points to a live `Obj`.
#[export_name = "_ZN5realm6ObjectC1ERKSt10shared_ptrINS_5RealmEERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn object_c1_obj(this: *mut u8, r: *const [usize; 2], o: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_obj(this, r, o)
    }
}

/// `Object(const std::shared_ptr<Realm>&, ObjLink)`: the object is looked up
/// before the schema.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`.
unsafe fn construct_from_link(this: *mut u8, r: *const [usize; 2], key: i64, table_key: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let rp = (*r)[0] as *mut u8;
        let parent = Obj::null();
        let o = crate::group::Group::at(realm_read_group(rp)).object(crate::types::ObjLink::new(key, table_key as u32));
        let s = schema_find_key(rp.add(REALM_SCHEMA), table_key as u32);
        construct_copying(this, r, s, &o as *const Obj as *const u8, &parent as *const Obj as *const u8, NULL_COL_KEY);
    }
}

/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`.
#[export_name = "_ZN5realm6ObjectC2ERKSt10shared_ptrINS_5RealmEENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn object_c2_link(this: *mut u8, r: *const [usize; 2], key: i64, table_key: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_link(this, r, key, table_key)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`.
#[export_name = "_ZN5realm6ObjectC1ERKSt10shared_ptrINS_5RealmEENS_7ObjLinkE"]
pub unsafe extern "C-unwind" fn object_c1_link(this: *mut u8, r: *const [usize; 2], key: i64, table_key: u64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_link(this, r, key, table_key)
    }
}

/// `r->read_group().get_table(s->table_key)` with `TableRef::operator->`.
///
/// # Safety
///
/// `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`.
unsafe fn schema_table(r: *const [usize; 2], s: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let g = realm_read_group((*r)[0] as *mut u8);
        let t = group_get_table(g, *f::<u32>(s, OBJECT_SCHEMA_TABLE_KEY));
        table_ref_arrow((&raw const t).cast())
    }
}

/// `template <> Object(const std::shared_ptr<Realm>&, const ObjectSchema*, ObjKey)`.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`.
unsafe fn construct_from_key(this: *mut u8, r: *const [usize; 2], s: *const u8, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = schema_table(r, s);
        let o = Table::from_ptr(t).clusters.get(key);
        construct_via_temp(this, r, s, &o as *const Obj as *const u8);
    }
}

/// `template <> Object(const std::shared_ptr<Realm>&, const ObjectSchema*, size_t)`:
/// the inline `Table::get_object(size_t)`.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`.
unsafe fn construct_from_index(this: *mut u8, r: *const [usize; 2], s: *const u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t = schema_table(r, s);
        let o = Table::from_ptr(t).clusters.get_at(ndx);
        construct_via_temp(this, r, s, &o as *const Obj as *const u8);
    }
}

/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`.
#[export_name = "_ZN5realm6ObjectC2INS_6ObjKeyEEERKSt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaET_"]
pub unsafe extern "C-unwind" fn object_c2_key_t(this: *mut u8, r: *const [usize; 2], s: *const u8, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_key(this, r, s, key)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`.
#[export_name = "_ZN5realm6ObjectC1INS_6ObjKeyEEERKSt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaET_"]
pub unsafe extern "C-unwind" fn object_c1_key_t(this: *mut u8, r: *const [usize; 2], s: *const u8, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_key(this, r, s, key)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`.
#[export_name = "_ZN5realm6ObjectC2ImEERKSt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaET_"]
pub unsafe extern "C-unwind" fn object_c2_index_t(this: *mut u8, r: *const [usize; 2], s: *const u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_index(this, r, s, ndx)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `s` points to a live `ObjectSchema`.
#[export_name = "_ZN5realm6ObjectC1ImEERKSt10shared_ptrINS_5RealmEEPKNS_12ObjectSchemaET_"]
pub unsafe extern "C-unwind" fn object_c1_index_t(this: *mut u8, r: *const [usize; 2], s: *const u8, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        construct_from_index(this, r, s, ndx)
    }
}

/// `Object(r, StringData object_type, key)`: `find_object_schema` (assert
/// compiled out), then the template constructor out of line.
///
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `data` and `size` are a class or property name: `size` bytes readable for the call.
#[export_name = "_ZN5realm6ObjectC2ERKSt10shared_ptrINS_5RealmEENS_10StringDataENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn object_c2_type_key(this: *mut u8, r: *const [usize; 2], data: *const u8, size: usize, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = schema_find_name(((*r)[0] as *const u8).add(REALM_SCHEMA), data, size);
        object_c1_key_t(this, r, s, key)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `data` and `size` are a class or property name: `size` bytes readable for the call.
#[export_name = "_ZN5realm6ObjectC1ERKSt10shared_ptrINS_5RealmEENS_10StringDataENS_6ObjKeyE"]
pub unsafe extern "C-unwind" fn object_c1_type_key(this: *mut u8, r: *const [usize; 2], data: *const u8, size: usize, key: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_c2_type_key(this, r, data, size, key)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `data` and `size` are a class or property name: `size` bytes readable for the call.
#[export_name = "_ZN5realm6ObjectC2ERKSt10shared_ptrINS_5RealmEENS_10StringDataEm"]
pub unsafe extern "C-unwind" fn object_c2_type_index(this: *mut u8, r: *const [usize; 2], data: *const u8, size: usize, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let s = schema_find_name(((*r)[0] as *const u8).add(REALM_SCHEMA), data, size);
        object_c1_index_t(this, r, s, ndx)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `r` points to a `shared_ptr<Realm>`. `data` and `size` are a class or property name: `size` bytes readable for the call.
#[export_name = "_ZN5realm6ObjectC1ERKSt10shared_ptrINS_5RealmEENS_10StringDataEm"]
pub unsafe extern "C-unwind" fn object_c1_type_index(this: *mut u8, r: *const [usize; 2], data: *const u8, size: usize, ndx: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_c2_type_index(this, r, data, size, ndx)
    }
}

// ---------------------------------------------------------------------------
// Copy, move, destruction
// ---------------------------------------------------------------------------

/// `Object(const Object&)`: the handle copy is null.
///
/// # Safety
///
/// `this` is `Object` storage. `other` points to a live `Object`.
unsafe fn object_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_copy(f(this, REALM), f(other, REALM));
        core::ptr::copy(other.add(OBJ), this.add(OBJ), SCHEMA + 8 - OBJ);
        *f::<[usize; 2]>(this, NOTIFIER) = [0, 0];
    }
}
/// # Safety
///
/// `this` is `Object` storage. `other` points to a live `Object`.
#[export_name = "_ZN5realm6ObjectC2ERKS0_"]
pub unsafe extern "C" fn object_c2_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_copy(this, other)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `other` points to a live `Object`.
#[export_name = "_ZN5realm6ObjectC1ERKS0_"]
pub unsafe extern "C" fn object_c1_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_copy(this, other)
    }
}

/// `Object(Object&&)`: both `shared_ptr`s are taken.
///
/// # Safety
///
/// `this` is `Object` storage. `other` points to a live `Object`.
unsafe fn object_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<[usize; 2]>(this, REALM) = *f::<[usize; 2]>(other, REALM);
        *f::<[usize; 2]>(other, REALM) = [0, 0];
        core::ptr::copy(other.add(OBJ), this.add(OBJ), SCHEMA + 8 - OBJ);
        *f::<[usize; 2]>(this, NOTIFIER) = *f::<[usize; 2]>(other, NOTIFIER);
        *f::<[usize; 2]>(other, NOTIFIER) = [0, 0];
    }
}
/// # Safety
///
/// `this` is `Object` storage. `other` points to a live `Object`.
#[export_name = "_ZN5realm6ObjectC2EOS0_"]
pub unsafe extern "C" fn object_c2_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_move(this, other)
    }
}
/// # Safety
///
/// `this` is `Object` storage. `other` points to a live `Object`.
#[export_name = "_ZN5realm6ObjectC1EOS0_"]
pub unsafe extern "C" fn object_c1_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_move(this, other)
    }
}

/// `~Object()`: the handle (unregister, release), then the realm.
///
/// # Safety
///
/// `this` points to a live `Object`. It is not used again.
unsafe fn object_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        handle_destroy(f(this, NOTIFIER));
        sp_destroy(f(this, REALM));
    }
}
/// # Safety
///
/// `this` points to a live `Object`. It is not used again.
#[export_name = "_ZN5realm6ObjectD2Ev"]
pub unsafe extern "C-unwind" fn object_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `Object`. It is not used again.
#[export_name = "_ZN5realm6ObjectD1Ev"]
pub unsafe extern "C-unwind" fn object_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        object_destroy(this)
    }
}

/// `Object& operator=(Object&&)`: member-wise; the handle resets before it
/// takes the other's notifier.
///
/// # Safety
///
/// `this` points to a live `Object`. `other` points to a live `Object`.
#[export_name = "_ZN5realm6ObjectaSEOS0_"]
pub unsafe extern "C-unwind" fn object_move_assign(this: *mut u8, other: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move_assign(f(this, REALM), f(other, REALM));
        core::ptr::copy(other.add(OBJ), this.add(OBJ), SCHEMA + 8 - OBJ);
        handle_reset(f(this, NOTIFIER));
        sp_move_assign(f(this, NOTIFIER), f(other, NOTIFIER));
        this
    }
}

/// `Object& operator=(const Object&)`: member-wise; copying a handle only
/// resets this one (unless it is self-assignment).
///
/// # Safety
///
/// `this` points to a live `Object`. `other` points to a live `Object`.
#[export_name = "_ZN5realm6ObjectaSERKS0_"]
pub unsafe extern "C-unwind" fn object_copy_assign(this: *mut u8, other: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_copy_assign(f(this, REALM), f(other, REALM));
        core::ptr::copy(other.add(OBJ), this.add(OBJ), SCHEMA + 8 - OBJ);
        if !core::ptr::eq(this, other) {
            handle_reset(f(this, NOTIFIER));
        }
        this
    }
}

// ---------------------------------------------------------------------------
// Members
// ---------------------------------------------------------------------------

/// `Object Object::freeze(std::shared_ptr<Realm> frozen_realm) const`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `Object`. `frozen` points to a live `shared_ptr<Realm>`.
#[export_name = "_ZNK5realm6Object6freezeESt10shared_ptrINS_5RealmEE"]
pub unsafe extern "C-unwind" fn object_freeze(ret: *mut u8, this: *const u8, frozen: *mut [usize; 2]) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut o = Obj::null();
        crate::transaction::import::import_copy_of_obj((&raw mut o).cast(), realm_transaction((*frozen)[0] as *mut u8), this.add(OBJ).cast());
        construct_from_obj(ret, frozen, &o as *const Obj as *const u8);
        ret
    }
}

/// # Safety
///
/// `this` points to a live `Object`.
#[export_name = "_ZNK5realm6Object9is_frozenEv"]
pub unsafe extern "C-unwind" fn object_is_frozen(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_is_frozen(realm(this))
    }
}

/// `void Object::verify_attached() const`.
///
/// # Safety
///
/// `this` points to a live `Object`.
unsafe fn verify_attached(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_verify_thread(realm(this));
        if !obj_is_valid(this.add(OBJ).cast()) {
            throw_invalidated(this);
        }
    }
}
/// # Safety
///
/// `this` points to a live `Object`.
#[export_name = "_ZNK5realm6Object15verify_attachedEv"]
pub unsafe extern "C-unwind" fn object_verify_attached(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this)
    }
}

/// `Property const& Object::property_for_name(StringData) const`: the
/// exception object is allocated before the `std::string` temporary of the
/// property name is built.
///
/// # Safety
///
/// `this` points to a live `Object`. `data` and `size` are a class or property name: `size` bytes readable for the call.
#[export_name = "_ZNK5realm6Object17property_for_nameENS_10StringDataE"]
pub unsafe extern "C-unwind" fn object_property_for_name(this: *const u8, data: *const u8, size: usize) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let schema = *f::<*const u8>(this, SCHEMA);
        let prop = object_schema_property_for_name(schema, data, size);
        if !prop.is_null() {
            return prop;
        }
        let e = ExceptionAlloc(__cxa_allocate_exception(EXC2_SIZE));
        let mut name = StdStringObj::new();
        std_string_from_view(name.ptr(), data, size);
        name.constructed(std_string_dispose);
        invalid_property_ctor(e.0, schema, name.ptr());
        name.destroy();
        let p = e.0;
        core::mem::forget(e);
        /// The thrown exception's destructor.
        ///
        /// # Safety
        /// `p` points to the constructed exception, not used again.
        unsafe extern "C" fn dtor(p: *mut u8) {
            // SAFETY: the runtime calls this once on the constructed exception.
            unsafe { exc2_d2(p, &raw const VT_INVALID_PROPERTY) }
        }
        __cxa_throw(p, &raw const TI_INVALID_PROPERTY, dtor)
    }
}

/// `std::string(const char* s, size_t n)`, with libstdc++'s null check.
///
/// # Safety
///
/// `s` points to writable, aligned storage for a `std::string`. `data` is
/// null, or points to `size` bytes readable for the call.
unsafe fn std_string_from_view(s: *mut u8, data: *const u8, size: usize) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if data.is_null() && size != 0 {
            throw_logic_error(c"basic_string: construction from null is not valid".as_ptr().cast());
        }
        std_string_from_bytes(s, if size == 0 { &[] } else { core::slice::from_raw_parts(data, size) });
    }
}

/// `void Object::validate_property_for_setter(Property const&) const`.
///
/// # Safety
///
/// `this` points to a live `Object`. `property` points to a live `Property`.
#[export_name = "_ZNK5realm6Object28validate_property_for_setterERKNS_8PropertyE"]
pub unsafe extern "C-unwind" fn object_validate_property_for_setter(this: *const u8, property: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        realm_verify_in_write(realm(this));
        if *f::<bool>(property, PROPERTY_IS_PRIMARY) {
            if !*f::<bool>(realm(this), REALM_IN_MIGRATION) {
                let e = ExceptionAlloc(__cxa_allocate_exception(EXC2_SIZE));
                modify_primary_key_ctor(e.0, *f::<*const u8>(this, SCHEMA), property);
                let p = e.0;
                core::mem::forget(e);
                /// The thrown exception's destructor.
                ///
                /// # Safety
                /// `p` points to the constructed exception, not used again.
                unsafe extern "C" fn dtor(p: *mut u8) {
                    // SAFETY: the runtime calls this once on the constructed exception.
                    unsafe { exc2_d2(p, &raw const VT_MODIFY_PK) }
                }
                __cxa_throw(p, &raw const TI_MODIFY_PK, dtor)
            }
            let table = *f::<TableRef>(this, OBJ);
            table_set_primary_key_column(Table::from_ptr(table_ref_arrow((&raw const table).cast())), NULL_COL_KEY);
        }
    }
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// `std::optional<KeyPathArray>`: a vector of vectors and the engaged flag.
#[repr(C)]
pub(super) struct OptKeyPaths {
    begin: *mut [*mut u8; 3],
    end: *mut [*mut u8; 3],
    cap: *mut [*mut u8; 3],
    engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptKeyPaths>() == 32);

impl Drop for OptKeyPaths {
    fn drop(&mut self) {
        // SAFETY: when engaged, `begin..end` are the constructed key paths of
        // the owned buffer.
        unsafe {
            if !self.engaged {
                return;
            }
            self.engaged = false;
            let mut p = self.begin;
            while p != self.end {
                let [b, _, c] = *p;
                if !b.is_null() {
                    operator_delete(b, c as usize - b as usize);
                }
                p = p.add(1);
            }
            if !self.begin.is_null() {
                operator_delete(self.begin as *mut u8, self.cap as usize - self.begin as usize);
            }
        }
    }
}

/// A `shared_ptr` temporary that is released when dropped.
pub(super) struct SpTemp(pub(super) [usize; 2]);
impl Drop for SpTemp {
    fn drop(&mut self) {
        // SAFETY: the temporary owns this `shared_ptr`.
        unsafe { sp_destroy(&mut self.0) }
    }
}

/// `m_notifier = std::make_shared<_impl::ObjectNotifier>(m_realm, m_obj)`
/// and `RealmCoordinator::register_notifier(m_notifier)`.
///
/// # Safety
///
/// `this` points to a live `Object`.
unsafe fn create_notifier(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        struct Block(*mut u8);
        impl Drop for Block {
            fn drop(&mut self) {
                // SAFETY: armed while the block holds no constructed notifier.
                unsafe { operator_delete(self.0, NOTIFIER_BLOCK) }
            }
        }
        let block = Block(operator_new(NOTIFIER_BLOCK));
        *f::<*const u8>(block.0, 0) = (&raw const VT_SP_NOTIFIER as *const u8).add(16);
        *f::<u64>(block.0, 8) = SP_COUNTS_ONE;
        let notifier = block.0.add(16);
        {
            let mut r = SpTemp([0, 0]);
            sp_copy(&mut r.0, f(this, REALM));
            crate::object_store::object_notifier::object_notifier_ctor1(notifier, &mut r.0, this.add(OBJ));
        }
        let ctrl = block.0;
        core::mem::forget(block);

        // `Handle::operator=(shared_ptr&&)`: reset, then take the new pointer.
        let h: *mut [usize; 2] = f(this, NOTIFIER);
        handle_reset(h);
        let mut new = [notifier as usize, ctrl as usize];
        sp_move_assign(h, &mut new);

        let mut arg = SpTemp([0, 0]);
        sp_copy(&mut arg.0, h);
        realm_coordinator_register_notifier((&raw mut arg.0).cast());
    }
}

/// `NotificationToken Object::add_notification_callback(CollectionChangeCallback, std::optional<KeyPathArray>) &`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `Object`. `callback` points to a live object of its C++ type. `key_paths` points to a live object of its C++ type.
#[export_name = "_ZNR5realm6Object25add_notification_callbackENS_24CollectionChangeCallbackESt8optionalISt6vectorIS3_ISt4pairINS_8TableKeyENS_6ColKeyEESaIS7_EESaIS9_EEE"]
pub unsafe extern "C-unwind" fn object_add_notification_callback(
    ret: *mut u8,
    this: *mut u8,
    callback: *mut [usize; 2],
    key_paths: *mut OptKeyPathsRepr,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        crate::object_store::shared_realm::verify_notifications_available(realm(this), 1);
        if (*f::<[usize; 2]>(this, NOTIFIER))[0] == 0 {
            create_notifier(this);
        }
        token_for_new_callback(ret, f(this, NOTIFIER), callback, key_paths)
    }
}

/// `return {m_notifier, m_notifier->add_callback(std::move(callback), std::move(key_path_array))}`
/// for a notifier `Handle` (shared by `Object` and `Collection`): the
/// token's `shared_ptr` is copied first, then the arguments are moved into
/// temporaries (key paths, then callback).
///
/// # Safety
///
/// `ret` is writable storage for the result. `handle` points to a live notifier `Handle`. `callback` points to a live object of its C++ type. `key_paths` points to a live object of its C++ type.
pub(super) unsafe fn token_for_new_callback(
    ret: *mut u8,
    handle: *mut [usize; 2],
    callback: *mut [usize; 2],
    key_paths: *mut OptKeyPathsRepr,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let notifier = (*handle)[0] as *mut u8;
        let mut token_sp = SpTemp([0, 0]);
        sp_copy(&mut token_sp.0, handle);
        let mut kp = OptKeyPaths { begin: core::ptr::null_mut(), end: core::ptr::null_mut(), cap: core::ptr::null_mut(), engaged: false };
        if (*key_paths).engaged {
            kp.begin = (*key_paths).words[0] as *mut _;
            kp.end = (*key_paths).words[1] as *mut _;
            kp.cap = (*key_paths).words[2] as *mut _;
            (*key_paths).words = [0; 3];
            kp.engaged = true;
        }
        let mut cb = SpTemp(*callback);
        *callback = [0, 0];
        let token = collection_notifier_add_callback(notifier, cb.0.as_mut_ptr() as *mut u8, &mut kp as *mut OptKeyPaths as *mut u8);
        notification_token_ctor(ret, (&raw mut token_sp.0).cast(), token);
        drop(cb);
        drop(kp);
        drop(token_sp);
        ret
    }
}

/// The caller's `std::optional<KeyPathArray>` argument.
#[repr(C)]
pub struct OptKeyPathsRepr {
    pub(crate) words: [usize; 3],
    pub(crate) engaged: bool,
}
const _: () = assert!(core::mem::size_of::<OptKeyPathsRepr>() == 32);

// ---------------------------------------------------------------------------
// _Sp_counted_ptr_inplace<ObjectNotifier>
// ---------------------------------------------------------------------------

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sp_notifier_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_notifier_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to the notifier control block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
pub unsafe extern "C" fn sp_notifier_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, NOTIFIER_BLOCK);
    }
}
/// `_M_dispose()`: the notifier's virtual destructor (slot 0).
///
/// # Safety
///
/// `this` points to the notifier control block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_notifier_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = this.add(16);
        let vt = *(obj as *const *const unsafe extern "C-unwind" fn(*mut u8));
        (*vt)(obj)
    }
}
/// # Safety
///
/// `this` points to the notifier control block.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_notifier_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, NOTIFIER_BLOCK);
    }
}
/// # Safety
///
/// `this` points to the notifier control block. `ti` points to a live `std::type_info`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl14ObjectNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_notifier_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
    }
}
