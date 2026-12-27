//! Port of `object-store/collection.cpp`: `realm::object_store::Collection`,
//! the base of the object-store `List`, `Set` and `Dictionary` accessors
//! (construction, copy, move, the attachment and transaction checks, the
//! audit hooks, the `Results`-backed aggregates and
//! `add_notification_callback`).
//!
//! `Collection` is 0x50 bytes: vptr (0), `shared_ptr<Realm> m_realm` (0x08),
//! `PropertyType m_type` (0x18, u16), `shared_ptr<CollectionBase> m_coll_base`
//! (0x20), `CopyableAtomic<const ObjectSchema*> m_object_schema` (0x30),
//! `CollectionNotifier::Handle<ListNotifier> m_notifier` (0x38, a
//! `shared_ptr` whose copy is null and whose reset first unregisters the
//! notifier) and `bool m_is_embedded` (0x48).
//!
//! The vtable and typeinfo of `Collection` and of
//! `_Sp_counted_ptr_inplace<ListNotifier>` are copied from the oracle object
//! in `collection_rtti.s`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use core::sync::atomic::{AtomicPtr, Ordering};

use super::object::{
    handle_destroy, handle_reset, sp_copy, sp_copy_assign, sp_destroy, sp_move_assign, token_for_new_callback,
    OnUnwind, OptKeyPathsRepr, SpTemp,
};
use crate::abi::layout as L;
use crate::cxx::{operator_delete, operator_new, PendingException};
use crate::db::{format_into, p_bytes, LocalString, Printable};
use crate::table_ref::{const_table_ref_arrow, table_ref_arrow, TableRefRepr};
use crate::obj::is_valid as obj_is_valid;
use crate::object_store::list_notifier::list_notifier_ctor1 as list_notifier_ctor;
use crate::object_store::schema::schema_find_name_const as schema_find_name;
use crate::object_store::shared_realm::{
    audit_context as realm_audit_context, is_frozen as realm_is_frozen,
    is_in_transaction as realm_is_in_transaction, read_group as realm_read_group,
    verify_thread as realm_verify_thread,
};
use crate::query::q::query_d1 as query_dtor;
use crate::object_store::results::aggregate::{
    results_average, results_max, results_min, results_sum,
};
use crate::object_store::results::core_impl::results_d1 as results_dtor;
use crate::object_store::results::ops::{
    results_snapshot_rvalue as results_snapshot, results_sort_keypaths,
};
use crate::object_store::shared_realm::coordinator::notify::register_notifier as realm_coordinator_register_notifier;
use crate::obj::get_target_table as obj_get_target_table;
use crate::object_store::object_schema::from_core_type_col as object_schema_from_core_type;
use crate::object_store::shared_realm::read_transaction_version as realm_read_transaction_version;
use crate::table::objects::get_class_name as table_get_class_name;

core::arch::global_asm!(include_str!("collection_rtti.s"), options(att_syntax));

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

pub(super) const REALM: usize = 0x08;
pub(super) const TYPE: usize = 0x18;
pub(super) const COLL: usize = 0x20;
const SCHEMA: usize = 0x30;
const NOTIFIER: usize = 0x38;
pub(super) const EMBEDDED: usize = 0x48;
pub(super) const COLLECTION_SIZE: usize = 0x50;
const _: () = assert!(NOTIFIER + 16 == EMBEDDED && EMBEDDED + 8 == COLLECTION_SIZE);

/// `Realm::m_schema`.
const REALM_SCHEMA: usize = 0x1b0;
/// `Realm::m_transaction` (`is_in_read_transaction()` tests it for null).
const REALM_TRANSACTION: usize = 0x198;
/// `Table::m_key`.
const TABLE_KEY: usize = 0x398;
/// `Table::m_table_type` (`Table::Type::Embedded` is 1).
const TABLE_TYPE: usize = 0x578;
/// `Obj::m_key`.
const OBJ_KEY: usize = 0x10;
/// `CollectionNotifier::m_have_callbacks`.
const NOTIFIER_HAVE_CALLBACKS: usize = 0x208;

/// `PropertyType::Object` and the mask `operator==` compares under (the
/// `Nullable`/`Flags` bits are ignored).
const PROPERTY_TYPE_OBJECT: u32 = 7;
const PROPERTY_TYPE_COMPARE_MASK: u32 = 0xfc3f;
/// `~PropertyType::Collection` (Array | Set | Dictionary).
const PROPERTY_TYPE_NOT_COLLECTION: u16 = 0xfc7f;

/// `CollectionBase` virtual slots (byte offsets).
const VS_SIZE: usize = 0x10;
const VS_INSERT_COLLECTION: usize = 0x30;
const VS_SET_COLLECTION: usize = 0x38;
const VS_CLONE_COLLECTION: usize = 0x88;
pub(super) const VS_GET_OBJ: usize = 0xa8;
pub(super) const VS_GET_COL_KEY: usize = 0xb0;
const VS_IS_ATTACHED: usize = 0xd0;
const VS_GET_DICTIONARY: usize = 0xe8;
const VS_GET_LIST: usize = 0xf0;
/// `Collection::type_name()`.
const VS_TYPE_NAME: usize = 0x20;
/// `AuditInterface::record_read`.
const VS_AUDIT_RECORD_READ: usize = 0x18;

/// `Mixed` type tag of `TypedLink`, and the `ObjLink` it carries.
const MIXED_TYPE_TYPED_LINK: i32 = 0x11;
const MIXED_LINK_KEY: usize = 8;
const MIXED_LINK_TABLE: usize = 16;

/// `sizeof(Obj)`, `sizeof(Results)`, `sizeof(Query)`.
pub(super) const OBJ_SIZE: usize = 0x40;
const RESULTS_SIZE: usize = 0x2d0;
pub(super) const QUERY_SIZE: usize = 0x88;

/// `make_shared<ListNotifier>`'s block: counts (0x10) + `ListNotifier` (0x258).
const NOTIFIER_BLOCK: usize = 0x268;
const SP_COUNTS_ONE: u64 = 0x1_0000_0001;

const INVALIDATED_OBJECT: i32 = 0x7da;
const WRONG_TRANSACTION_STATE: i32 = 0x7d5;
const STALE_ACCESSOR: i32 = 0x7d9;
const OBJECT_TYPE_MISMATCH: i32 = 0xbcb;

use crate::types::StringData as StrRet;
use crate::object_store::shared_realm::VersionId;
const _: () = assert!(core::mem::size_of::<StrRet>() == 16 && core::mem::size_of::<VersionId>() == 16);

extern "C" {
    #[link_name = "_ZTVN5realm12object_store10CollectionE"]
    static VT_COLLECTION: [*const u8; 7];
    #[link_name = "_ZTVN5realm4ListE"]
    static VT_LIST: u8;
    #[link_name = "_ZTVN5realm12object_store10DictionaryE"]
    static VT_DICTIONARY: u8;
    #[link_name = "_ZTVSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE"]
    static VT_SP_NOTIFIER: [*const u8; 7];
}

#[inline]
pub(super) fn f<T>(p: *const u8, off: usize) -> *mut T {
    p.wrapping_add(off) as *mut T
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`. `vt` is a vtable address point.
pub(super) unsafe fn set_vptr(this: *mut u8, vt: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *(this as *mut *const u8) = vt.add(16);
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
pub(super) unsafe fn realm(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(this, REALM)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
pub(super) unsafe fn coll(this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        *f::<*mut u8>(this, COLL)
    }
}

/// A pointer-sized virtual slot of a C++ object.
///
/// # Safety
///
/// `obj` points to a live object (an `Obj` or polymorphic object, per the signature).
pub(super) unsafe fn vslot<F: Copy>(obj: *const u8, off: usize) -> F {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let vt = *(obj as *const *const u8);
        *(vt.add(off) as *const F)
    }
}

/// `m_type == PropertyType::Object`: `operator==` on `PropertyType` ignores
/// the `Indexed`/`Nullable` flag bits.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
pub(super) unsafe fn is_object(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        ((*f::<u16>(this, TYPE) as u32 ^ PROPERTY_TYPE_OBJECT) & PROPERTY_TYPE_COMPARE_MASK) == 0
    }
}

/// # Safety
///
/// `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
pub(super) unsafe fn cb_get_obj(c: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vslot::<unsafe extern "C-unwind" fn(*const u8) -> *const u8>(c, VS_GET_OBJ)(c)
    }
}

/// # Safety
///
/// `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
pub(super) unsafe fn cb_get_col_key(c: *const u8) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vslot::<unsafe extern "C-unwind" fn(*const u8) -> i64>(c, VS_GET_COL_KEY)(c)
    }
}

/// `const char* type_name() const` of the most derived class.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
unsafe fn type_name(this: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        vslot::<unsafe extern "C-unwind" fn(*const u8) -> *const u8>(this, VS_TYPE_NAME)(this)
    }
}

/// `ObjectSchema::from_core_type(col) & ~PropertyType::Collection`.
///
/// # Safety
///
/// `col` is a valid column key.
unsafe fn element_type(col: i64) -> u16 {
    // SAFETY: the caller guarantees `col`.
    unsafe {
        (object_schema_from_core_type(col) as u16) & PROPERTY_TYPE_NOT_COLLECTION
    }
}

/// `CollectionBase::get_target_table()` (inline): `get_obj().get_target_table(get_col_key())`.
///
/// # Safety
///
/// `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
pub(super) unsafe fn cb_get_target_table(c: *const u8) -> TableRefRepr {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = cb_get_obj(c);
        let col = cb_get_col_key(c);
        obj_get_target_table(obj.cast(), col)
    }
}

// ---------------------------------------------------------------------------
// Exceptions
// ---------------------------------------------------------------------------

/// `Printable(const char*)`: a string view of the C string.
///
/// # Safety
///
/// `s` is NUL-terminated.
unsafe fn p_cstr(s: *const u8) -> Printable {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        p_bytes(core::ffi::CStr::from_ptr(s.cast()).to_bytes())
    }
}

/// `throw E(code, util::format(fmt, type_name()))` for `LogicError` and its
/// classes that only replace the vtable: the exception is allocated first,
/// then the message is formatted, the base is built from it and the message
/// is destroyed.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `vtable` is the `List` or `Dictionary` vtable. `ti` is the exception's typeinfo.
unsafe fn throw_formatted_type_name(
    this: *const u8,
    code: i32,
    fmt: &core::ffi::CStr,
    vtable: *const u8,
    ti: *const u8,
    dtor: unsafe extern "C" fn(*mut u8),
) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let pe = PendingException::new(L::Exception_SIZE);
        let name = type_name(this);
        let mut msg = LocalString::with(|p| format_into(p, fmt, &[p_cstr(name)]));
        let m = msg.bytes();
        crate::exceptions::logic_error_c1(pe.ptr(), code, m.len(), m.as_ptr());
        if !vtable.is_null() {
            set_vptr(pe.ptr(), vtable);
        }
        msg.destroy();
        pe.throw(ti, dtor)
    }
}

/// # Safety
///
/// `p` points to the live (or writable) object it names.
unsafe extern "C" fn logic_error_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::exceptions::LogicError::d1(p)
    }
}
/// # Safety
///
/// `p` points to the live (or writable) object it names.
unsafe extern "C" fn wrong_transaction_state_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::exceptions::WrongTransactionState::d1(p)
    }
}
/// # Safety
///
/// `p` points to the live (or writable) object it names.
unsafe extern "C" fn invalid_argument_d1(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::exceptions::InvalidArgument::d1(p)
    }
}

/// The cold half of `verify_attached()`.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[cold]
unsafe fn throw_not_attached(this: *const u8) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::exceptions::LogicError as E;
        let fmt: &core::ffi::CStr = if coll(this).is_null() {
            c"%1 was never initialized and is invalid."
        } else {
            c"%1 is no longer valid. Either the parent object was deleted or the containing Realm has been invalidated or closed."
        };
        throw_formatted_type_name(this, INVALIDATED_OBJECT, fmt, core::ptr::null(), E::TI.as_ptr().cast(), logic_error_d1)
    }
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

/// `Collection(PropertyType) noexcept`.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
unsafe fn collection_default(this: *mut u8, ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(this, 0, COLLECTION_SIZE);
        set_vptr(this, (&raw const VT_COLLECTION).cast());
        *f::<u16>(this, TYPE) = ty as u16;
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage.
#[export_name = "_ZN5realm12object_store10CollectionC2ENS_12PropertyTypeE"]
pub unsafe extern "C" fn collection_c2_type(this: *mut u8, ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_default(this, ty)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage.
#[export_name = "_ZN5realm12object_store10CollectionC1ENS_12PropertyTypeE"]
pub unsafe extern "C" fn collection_c1_type(this: *mut u8, ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_default(this, ty)
    }
}

/// `Collection(std::shared_ptr<Realm>&&, CollectionBasePtr&&, PropertyType)`:
/// both pointers are moved in, then `m_is_embedded` is computed (only for
/// `Object` elements) from the target table's type.
///
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
unsafe fn collection_main(this: *mut u8, r: *mut [usize; 2], c: *mut [usize; 2], ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, (&raw const VT_COLLECTION).cast());
        *f::<[usize; 2]>(this, REALM) = *r;
        *r = [0, 0];
        *f::<[usize; 2]>(this, COLL) = *c;
        *c = [0, 0];
        *f::<u16>(this, TYPE) = ty as u16;
        *f::<usize>(this, SCHEMA) = 0;
        *f::<[usize; 2]>(this, NOTIFIER) = [0, 0];
        let mut embedded = false;
        if (ty ^ PROPERTY_TYPE_OBJECT) & PROPERTY_TYPE_COMPARE_MASK == 0 {
            let guard = OnUnwind(|| {
                handle_destroy(f(this, NOTIFIER));
                sp_destroy(f(this, COLL));
                sp_destroy(f(this, REALM));
            });
            let target = cb_get_target_table(coll(this));
            embedded = *table_ref_arrow(&target).add(TABLE_TYPE) == 1;
            core::mem::forget(guard);
        }
        *f::<bool>(this, EMBEDDED) = embedded;
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
#[export_name = "_ZN5realm12object_store10CollectionC2EOSt10shared_ptrINS_5RealmEEOS2_INS_14CollectionBaseEENS_12PropertyTypeE"]
pub unsafe extern "C-unwind" fn collection_c2_main(this: *mut u8, r: *mut [usize; 2], c: *mut [usize; 2], ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_main(this, r, c, ty)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
#[export_name = "_ZN5realm12object_store10CollectionC1EOSt10shared_ptrINS_5RealmEEOS2_INS_14CollectionBaseEENS_12PropertyTypeE"]
pub unsafe extern "C-unwind" fn collection_c1_main(this: *mut u8, r: *mut [usize; 2], c: *mut [usize; 2], ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_main(this, r, c, ty)
    }
}

/// `Collection(const Object&, const Property*)`: the collection pointer is
/// fetched before the realm is copied.
///
/// # Safety
///
/// `this` is `object_store::Collection` storage. `parent` points to a live `Obj`. `prop` points to a live `Property`.
unsafe fn collection_from_object(this: *mut u8, parent: *const u8, prop: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ty = *f::<u16>(prop, 0x40) as u32;
        let col = *f::<i64>(prop, 0x90);
        let mut c = SpTemp([0, 0]);
        crate::obj::collections::get_collection_ptr((&raw mut c.0).cast(), parent.add(0x10).cast(), col);
        let mut r = SpTemp([0, 0]);
        sp_copy(&mut r.0, parent as *const [usize; 2]);
        collection_main(this, &mut r.0, &mut c.0, ty);
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `parent` points to a live `Obj`. `prop` points to a live `Property`.
#[export_name = "_ZN5realm12object_store10CollectionC2ERKNS_6ObjectEPKNS_8PropertyE"]
pub unsafe extern "C-unwind" fn collection_c2_object(this: *mut u8, parent: *const u8, prop: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_object(this, parent, prop)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `parent` points to a live `Obj`. `prop` points to a live `Property`.
#[export_name = "_ZN5realm12object_store10CollectionC1ERKNS_6ObjectEPKNS_8PropertyE"]
pub unsafe extern "C-unwind" fn collection_c1_object(this: *mut u8, parent: *const u8, prop: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_object(this, parent, prop)
    }
}

/// `Collection(std::shared_ptr<Realm>, const Obj&, ColKey)`.
///
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `obj` points to a live object (an `Obj` or polymorphic object, per the signature).
unsafe fn collection_from_obj(this: *mut u8, r: *mut [usize; 2], obj: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ty = element_type(col);
        let mut c = SpTemp([0, 0]);
        crate::obj::collections::get_collection_ptr((&raw mut c.0).cast(), obj.cast(), col);
        collection_main(this, r, &mut c.0, ty as u32);
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `obj` points to a live object (an `Obj` or polymorphic object, per the signature).
#[export_name = "_ZN5realm12object_store10CollectionC2ESt10shared_ptrINS_5RealmEERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn collection_c2_obj(this: *mut u8, r: *mut [usize; 2], obj: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_obj(this, r, obj, col)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `obj` points to a live object (an `Obj` or polymorphic object, per the signature).
#[export_name = "_ZN5realm12object_store10CollectionC1ESt10shared_ptrINS_5RealmEERKNS_3ObjENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn collection_c1_obj(this: *mut u8, r: *mut [usize; 2], obj: *const u8, col: i64) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_obj(this, r, obj, col)
    }
}

/// `Collection(std::shared_ptr<Realm>, const CollectionBase&)`: the element
/// type is computed before the collection is cloned.
///
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `src` points to a live `object_store::Collection`.
unsafe fn collection_from_base(this: *mut u8, r: *mut [usize; 2], src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ty = element_type(cb_get_col_key(src));
        let mut c = SpTemp([0, 0]);
        vslot::<unsafe extern "C-unwind" fn(*mut [usize; 2], *const u8) -> *mut [usize; 2]>(src, VS_CLONE_COLLECTION)(&mut c.0, src);
        collection_main(this, r, &mut c.0, ty as u32);
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `src` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionC2ESt10shared_ptrINS_5RealmEERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn collection_c2_base(this: *mut u8, r: *mut [usize; 2], src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_base(this, r, src)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `src` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionC1ESt10shared_ptrINS_5RealmEERKNS_14CollectionBaseE"]
pub unsafe extern "C-unwind" fn collection_c1_base(this: *mut u8, r: *mut [usize; 2], src: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_base(this, r, src)
    }
}

/// `Collection(std::shared_ptr<Realm>, CollectionBasePtr)`.
///
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
unsafe fn collection_from_ptr(this: *mut u8, r: *mut [usize; 2], c: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let ty = element_type(cb_get_col_key((*c)[0] as *const u8));
        collection_main(this, r, c, ty as u32);
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
#[export_name = "_ZN5realm12object_store10CollectionC2ESt10shared_ptrINS_5RealmEES2_INS_14CollectionBaseEE"]
pub unsafe extern "C-unwind" fn collection_c2_ptr(this: *mut u8, r: *mut [usize; 2], c: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_ptr(this, r, c)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `r` points to a `shared_ptr<Realm>`. `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
#[export_name = "_ZN5realm12object_store10CollectionC1ESt10shared_ptrINS_5RealmEES2_INS_14CollectionBaseEE"]
pub unsafe extern "C-unwind" fn collection_c1_ptr(this: *mut u8, r: *mut [usize; 2], c: *mut [usize; 2]) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_from_ptr(this, r, c)
    }
}

/// `Collection(const Collection&)`: the notifier handle is not copied.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `other` points to a live `object_store::Collection`.
unsafe fn collection_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, (&raw const VT_COLLECTION).cast());
        sp_copy(f(this, REALM), f(other, REALM));
        *f::<u16>(this, TYPE) = *f::<u16>(other, TYPE);
        sp_copy(f(this, COLL), f(other, COLL));
        *f::<usize>(this, SCHEMA) = *f::<usize>(other, SCHEMA);
        *f::<[usize; 2]>(this, NOTIFIER) = [0, 0];
        *f::<u8>(this, EMBEDDED) = *f::<u8>(other, EMBEDDED);
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `other` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionC2ERKS1_"]
pub unsafe extern "C" fn collection_c2_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_copy(this, other)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `other` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionC1ERKS1_"]
pub unsafe extern "C" fn collection_c1_copy(this: *mut u8, other: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_copy(this, other)
    }
}

/// `Collection(Collection&&)`.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `other` points to a live `object_store::Collection`.
unsafe fn collection_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, (&raw const VT_COLLECTION).cast());
        for off in [REALM, COLL, NOTIFIER] {
            *f::<[usize; 2]>(this, off) = *f::<[usize; 2]>(other, off);
            *f::<[usize; 2]>(other, off) = [0, 0];
        }
        *f::<u16>(this, TYPE) = *f::<u16>(other, TYPE);
        *f::<usize>(this, SCHEMA) = *f::<usize>(other, SCHEMA);
        *f::<u8>(this, EMBEDDED) = *f::<u8>(other, EMBEDDED);
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `other` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionC2EOS1_"]
pub unsafe extern "C" fn collection_c2_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_move(this, other)
    }
}
/// # Safety
///
/// `this` is `object_store::Collection` storage. `other` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionC1EOS1_"]
pub unsafe extern "C" fn collection_c1_move(this: *mut u8, other: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_move(this, other)
    }
}

/// `~Collection()`: the handle, then the collection, then the realm.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
unsafe fn collection_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        set_vptr(this, (&raw const VT_COLLECTION).cast());
        handle_destroy(f(this, NOTIFIER));
        sp_destroy(f(this, COLL));
        sp_destroy(f(this, REALM));
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionD2Ev"]
pub unsafe extern "C-unwind" fn collection_d2(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionD1Ev"]
pub unsafe extern "C-unwind" fn collection_d1(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_destroy(this)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionD0Ev"]
pub unsafe extern "C-unwind" fn collection_d0(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        collection_destroy(this);
        operator_delete(this, COLLECTION_SIZE);
    }
}

/// `m_object_schema = other.m_object_schema` (a sequentially consistent store).
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `v` points to a live value.
unsafe fn store_schema(this: *mut u8, v: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        (*f::<AtomicPtr<u8>>(this, SCHEMA)).store(v, Ordering::SeqCst);
    }
}

/// `Collection& operator=(Collection&&)`.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `other` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionaSEOS1_"]
pub unsafe extern "C-unwind" fn collection_move_assign(this: *mut u8, other: *mut u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_move_assign(f(this, REALM), f(other, REALM));
        *f::<u16>(this, TYPE) = *f::<u16>(other, TYPE);
        sp_move_assign(f(this, COLL), f(other, COLL));
        store_schema(this, *f::<*mut u8>(other, SCHEMA));
        handle_reset(f(this, NOTIFIER));
        sp_move_assign(f(this, NOTIFIER), f(other, NOTIFIER));
        *f::<u8>(this, EMBEDDED) = *f::<u8>(other, EMBEDDED);
        this
    }
}

/// `Collection& operator=(const Collection&)`: a handle copy-assignment only
/// resets this handle.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `other` points to a live `object_store::Collection`.
#[export_name = "_ZN5realm12object_store10CollectionaSERKS1_"]
pub unsafe extern "C-unwind" fn collection_copy_assign(this: *mut u8, other: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        sp_copy_assign(f(this, REALM), f(other, REALM));
        *f::<u16>(this, TYPE) = *f::<u16>(other, TYPE);
        sp_copy_assign(f(this, COLL), f(other, COLL));
        store_schema(this, *f::<*mut u8>(other, SCHEMA));
        if !core::ptr::eq(this, other) {
            handle_reset(f(this, NOTIFIER));
        }
        *f::<u8>(this, EMBEDDED) = *f::<u8>(other, EMBEDDED);
        this
    }
}

// ---------------------------------------------------------------------------
// Checks and accessors
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
unsafe fn is_valid(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let r = realm(this);
        if r.is_null() || coll(this).is_null() {
            return false;
        }
        realm_verify_thread(r);
        if (*f::<usize>(realm(this), REALM_TRANSACTION)) == 0 {
            return false;
        }
        let c = coll(this);
        vslot::<unsafe extern "C-unwind" fn(*const u8) -> bool>(c, VS_IS_ATTACHED)(c)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection8is_validEv"]
pub unsafe extern "C-unwind" fn collection_is_valid(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        is_valid(this)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
pub(super) unsafe fn verify_attached(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !is_valid(this) {
            throw_not_attached(this);
        }
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection15verify_attachedEv"]
pub unsafe extern "C-unwind" fn collection_verify_attached(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
pub(super) unsafe fn verify_in_transaction(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        if !realm_is_in_transaction(realm(this)) {
            use crate::exceptions::WrongTransactionState as E;
            throw_formatted_type_name(
                this,
                WRONG_TRANSACTION_STATE,
                c"Cannot modify managed %1 outside of a write transaction.",
                E::VTABLE.as_ptr().cast(),
                E::TI.as_ptr().cast(),
                wrong_transaction_state_d1,
            );
        }
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection21verify_in_transactionEv"]
pub unsafe extern "C-unwind" fn collection_verify_in_transaction(this: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection9is_frozenEv"]
pub unsafe extern "C-unwind" fn collection_is_frozen(this: *const u8) -> bool {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        realm_is_frozen(realm(this))
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection21get_parent_object_keyEv"]
pub unsafe extern "C-unwind" fn collection_get_parent_object_key(this: *const u8) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        *f::<i64>(cb_get_obj(coll(this)), OBJ_KEY)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection21get_parent_column_keyEv"]
pub unsafe extern "C-unwind" fn collection_get_parent_column_key(this: *const u8) -> i64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        cb_get_col_key(coll(this))
    }
}

/// `m_coll_base->get_table()->get_key()`: the table of the owning object.
///
/// # Safety
///
/// `c` points to a live `CollectionBase` (for a constructor, a `shared_ptr` to one, moved from).
unsafe fn owner_table_key(c: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let t: TableRefRepr = *(cb_get_obj(c) as *const TableRefRepr);
        *f::<u32>(const_table_ref_arrow(&t), TABLE_KEY)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection20get_parent_table_keyEv"]
pub unsafe extern "C-unwind" fn collection_get_parent_table_key(this: *const u8) -> u32 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        owner_table_key(coll(this))
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection4sizeEv"]
pub unsafe extern "C-unwind" fn collection_size(this: *const u8) -> usize {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let c = coll(this);
        vslot::<unsafe extern "C-unwind" fn(*const u8) -> usize>(c, VS_SIZE)(c)
    }
}

/// `const ObjectSchema& get_object_schema() const`: looked up by the target
/// table's class name once and cached.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection17get_object_schemaEv"]
pub unsafe extern "C-unwind" fn collection_get_object_schema(this: *const u8) -> *const u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        let cached = (*f::<AtomicPtr<u8>>(this, SCHEMA)).load(Ordering::SeqCst);
        if !cached.is_null() {
            return cached;
        }
        let target = cb_get_target_table(coll(this));
        let name = table_get_class_name(Table::from_ptr(table_ref_arrow(&target)));
        let it = schema_find_name(realm(this).add(REALM_SCHEMA), name.data, name.size);
        store_schema(this as *mut u8, it as *mut u8);
        it
    }
}

/// `void validate(const Obj&) const`.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `obj` points to a live object (an `Obj` or polymorphic object, per the signature).
#[export_name = "_ZNK5realm12object_store10Collection8validateERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn collection_validate(this: *const u8, obj: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        if !obj_is_valid(obj.cast()) {
            crate::cluster_tree::throw_stale_accessor(b"Object has been deleted or invalidated");
        }
        let _ = STALE_ACCESSOR;
        let target = cb_get_target_table(coll(this));
        let obj_table: TableRefRepr = *(obj as *const TableRefRepr);
        if obj_table.table == target.table && obj_table.version == target.version {
            return;
        }
        throw_type_mismatch(this, &obj_table, &target)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[cold]
unsafe fn throw_type_mismatch(this: *const u8, obj_table: &TableRefRepr, target: &TableRefRepr) -> ! {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        use crate::exceptions::InvalidArgument as E;
        let pe = PendingException::new(L::Exception_SIZE);
        let target_name = table_get_class_name(Table::from_ptr(table_ref_arrow(target)));
        let name = type_name(this);
        let obj_name = table_get_class_name(Table::from_ptr(table_ref_arrow(obj_table)));
        let mut args: [Printable; 3] = [p_bytes(b""), p_cstr(name), p_bytes(b"")];
        crate::to_string::printable_ctor_c1((&mut args[0] as *mut Printable).cast(), obj_name.data, obj_name.size);
        crate::to_string::printable_ctor_c1((&mut args[2] as *mut Printable).cast(), target_name.data, target_name.size);
        let mut msg = LocalString::format(c"Object of type (%1) does not match %2 type (%3)", &args);
        let m = msg.bytes();
        crate::exceptions::invalid_argument_c1(pe.ptr(), OBJECT_TYPE_MISMATCH, m.len(), m.as_ptr());
        msg.destroy();
        pe.throw(E::TI.as_ptr().cast(), invalid_argument_d1)
    }
}

// ---------------------------------------------------------------------------
// Audit hooks and hash
// ---------------------------------------------------------------------------

type RecordRead = unsafe extern "C-unwind" fn(*mut u8, VersionId, *const u8, *const u8, i64);

/// `void record_audit_read(const Obj&) const`.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `obj` points to a live object (an `Obj` or polymorphic object, per the signature).
#[export_name = "_ZNK5realm12object_store10Collection17record_audit_readERKNS_3ObjE"]
pub unsafe extern "C-unwind" fn collection_record_audit_read_obj(this: *const u8, obj: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let audit = realm_audit_context(realm(this));
        if audit.is_null() {
            return;
        }
        let record = vslot::<RecordRead>(audit, VS_AUDIT_RECORD_READ);
        let col = cb_get_col_key(coll(this));
        let parent = cb_get_obj(coll(this));
        let version = realm_read_transaction_version(realm(this));
        record(audit, version, obj, parent, col)
    }
}

/// `void record_audit_read(const Mixed&) const`: only typed links are recorded.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `value` points to a live `Mixed`.
#[export_name = "_ZNK5realm12object_store10Collection17record_audit_readERKNS_5MixedE"]
pub unsafe extern "C-unwind" fn collection_record_audit_read_mixed(this: *const u8, value: *const u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let audit = realm_audit_context(realm(this));
        if audit.is_null() || *(value as *const i32) != MIXED_TYPE_TYPED_LINK {
            return;
        }
        let record = vslot::<RecordRead>(audit, VS_AUDIT_RECORD_READ);
        let col = cb_get_col_key(coll(this));
        let parent = cb_get_obj(coll(this));
        let group = realm_read_group(realm(this));
        let mut obj = [0u64; OBJ_SIZE / 8];
        crate::group::get_object(
            obj.as_mut_ptr().cast(),
            group,
            crate::types::ObjLink::new(*f::<i64>(value, MIXED_LINK_KEY), *f::<u32>(value, MIXED_LINK_TABLE)),
        );
        let version = realm_read_transaction_version(realm(this));
        record(audit, version, obj.as_ptr().cast(), parent, col)
    }
}

/// `h ^= v + 0x9e3779b9 + (h << 6) + (h >> 2)`.
fn hash_step(h: u64, v: u64) -> u64 {
    h ^ v.wrapping_add(0x9e37_79b9).wrapping_add(h << 6).wrapping_add(h >> 2)
}

/// `size_t hash() const noexcept`: `hash_combine(owner key, table key, col key)`,
/// combined from the last argument back.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection4hashEv"]
pub unsafe extern "C-unwind" fn collection_hash(this: *const u8) -> u64 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let c = coll(this);
        let col = cb_get_col_key(c);
        let table = owner_table_key(c);
        let owner = *f::<i64>(cb_get_obj(c), OBJ_KEY);
        hash_step(hash_step(hash_step(0, col as u64), table as u64), owner as u64)
    }
}

// ---------------------------------------------------------------------------
// Nested collections
// ---------------------------------------------------------------------------

/// # Safety
///
/// `this` points to a live `object_store::Collection`. `path` points to a live `PathElement`.
#[export_name = "_ZN5realm12object_store10Collection17insert_collectionERKNS_11PathElementENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn collection_insert_collection(this: *mut u8, path: *const u8, ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = coll(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, *const u8, u32)>(c, VS_INSERT_COLLECTION)(c, path, ty)
    }
}

/// # Safety
///
/// `this` points to a live `object_store::Collection`. `path` points to a live `PathElement`.
#[export_name = "_ZN5realm12object_store10Collection14set_collectionERKNS_11PathElementENS_14CollectionTypeE"]
pub unsafe extern "C-unwind" fn collection_set_collection(this: *mut u8, path: *const u8, ty: u32) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_in_transaction(this);
        let c = coll(this);
        vslot::<unsafe extern "C-unwind" fn(*mut u8, *const u8, u32)>(c, VS_SET_COLLECTION)(c, path, ty)
    }
}

/// `List{m_realm, m_coll_base->get_list(path)}` and the dictionary
/// counterpart: the realm is copied first; the derived accessor's
/// constructor is the inline `Collection(realm, coll)` plus its vptr.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`. `path` points to a live `PathElement`. `vtable` is the `List` or `Dictionary` vtable.
unsafe fn nested(ret: *mut u8, this: *const u8, path: *const u8, slot: usize, vtable: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = SpTemp([0, 0]);
        sp_copy(&mut r.0, f(this, REALM));
        let mut got = SpTemp([0, 0]);
        let c = coll(this);
        vslot::<unsafe extern "C-unwind" fn(*mut [usize; 2], *const u8, *const u8) -> *mut [usize; 2]>(c, slot)(&mut got.0, c, path);
        let mut arg = SpTemp(got.0);
        got.0 = [0, 0];
        let ty = element_type(cb_get_col_key(arg.0[0] as *const u8));
        collection_main(ret, &mut r.0, &mut arg.0, ty as u32);
        set_vptr(ret, vtable);
        drop(arg);
        drop(got);
        ret
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`. `path` points to a live `PathElement`.
#[export_name = "_ZNK5realm12object_store10Collection8get_listERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn collection_get_list(ret: *mut u8, this: *const u8, path: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        nested(ret, this, path, VS_GET_LIST, &raw const VT_LIST)
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`. `path` points to a live `PathElement`.
#[export_name = "_ZNK5realm12object_store10Collection14get_dictionaryERKNS_11PathElementE"]
pub unsafe extern "C-unwind" fn collection_get_dictionary(ret: *mut u8, this: *const u8, path: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        nested(ret, this, path, VS_GET_DICTIONARY, &raw const VT_DICTIONARY)
    }
}

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

/// The by-value arguments of `Results(realm, coll, std::optional<Query>, SortDescriptor)`,
/// destroyed after the call in the oracle's order: realm, collection, query,
/// sort descriptor. The query buffer stays uninitialised while disengaged.
#[repr(C)]
struct ResultsArgs {
    realm: [usize; 2],
    coll: [usize; 2],
    sort: [u64; L::SortDescriptor_SIZE / 8],
    query: core::mem::MaybeUninit<[u64; QUERY_SIZE / 8]>,
    query_engaged: bool,
}

/// Destroys the arguments in place, on return and on unwind (the caller of a
/// constructor taking them by value destroys them in both cases).
struct ResultsArgsGuard(*mut ResultsArgs);
impl Drop for ResultsArgsGuard {
    fn drop(&mut self) {
        // SAFETY: the arguments are built before the guard is armed; the
        // query is destroyed only if engaged.
        unsafe {
            let a = self.0;
            sp_destroy(&raw mut (*a).realm);
            sp_destroy(&raw mut (*a).coll);
            if (*a).query_engaged {
                (*a).query_engaged = false;
                query_dtor((*a).query.as_mut_ptr().cast());
            }
            crate::sort_descriptor::sort_d2((&raw mut (*a).sort).cast());
        }
    }
}

/// Builds the `Results` with the given sort descriptor, constructed first by
/// `make_sort` (which owns it from then on), and the collection pointer
/// `make_coll` writes; the realm is copied last.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
unsafe fn results_build(
    ret: *mut u8,
    this: *const u8,
    make_sort: impl FnOnce(*mut u8),
    make_coll: impl FnOnce(*mut [usize; 2]),
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut a = core::mem::MaybeUninit::<ResultsArgs>::uninit();
        let p = a.as_mut_ptr();
        make_sort((&raw mut (*p).sort).cast());
        (&raw mut (*p).realm).write([0, 0]);
        (&raw mut (*p).coll).write([0, 0]);
        (&raw mut (*p).query_engaged).write(false);
        let guard = ResultsArgsGuard(p);
        make_coll(&raw mut (*p).coll);
        sp_copy(&raw mut (*p).realm, f(this, REALM));
        crate::object_store::results::core_impl::results_collection_sort_c1(
            ret,
            (&raw mut (*p).realm).cast(),
            (&raw mut (*p).coll).cast(),
            (*p).query.as_mut_ptr().cast(),
            (&raw mut (*p).sort).cast(),
        );
        drop(guard);
        ret
    }
}

/// [`results_build`] over a copy of `m_coll_base`.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
unsafe fn results_with(ret: *mut u8, this: *const u8, make_sort: impl FnOnce(*mut u8)) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_build(ret, this, make_sort, |c| sp_copy(c, f(this, COLL)))
    }
}

/// `Results(m_realm, coll, std::nullopt, SortDescriptor())` for a collection
/// pointer that `make_coll` writes after the sort descriptor is built.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
pub(super) unsafe fn results_over(ret: *mut u8, this: *const u8, make_coll: impl FnOnce(*mut [usize; 2])) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        results_build(ret, this, |p| sort_descriptor_default(p), make_coll)
    }
}

/// `SortDescriptor()`: the vptr and empty vectors.
///
/// # Safety
///
/// `p` points to the live (or writable) object it names.
pub(super) unsafe fn sort_descriptor_default(p: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        core::ptr::write_bytes(p, 0, L::SortDescriptor_SIZE);
        *(p as *mut *const u8) = (&raw const crate::sort_descriptor::SORT_DESCRIPTOR_VTABLE).cast::<u8>().add(16);
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
unsafe fn as_results(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        results_with(ret, this, |p| sort_descriptor_default(p))
    }
}
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection10as_resultsEv"]
pub unsafe extern "C-unwind" fn collection_as_results(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        as_results(ret, this)
    }
}

/// `Results sort(SortDescriptor order) const`: `std::move(order)` copies
/// (the class has a user-declared destructor, so no move constructor).
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`. `order` points to a live object of its C++ type.
#[export_name = "_ZNK5realm12object_store10Collection4sortENS_14SortDescriptorE"]
pub unsafe extern "C-unwind" fn collection_sort(ret: *mut u8, this: *const u8, order: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        results_with(ret, this, |p| crate::sort_descriptor::sort_descriptor_copy(p, order))
    }
}

/// `as_results()` built in place in a stack buffer (a `Results` is not
/// relocatable) and destroyed when dropped. Never moved once filled.
struct ResultsTemp {
    buf: [u64; RESULTS_SIZE / 8],
    live: bool,
}
impl ResultsTemp {
    fn new() -> Self {
        ResultsTemp { buf: [0; RESULTS_SIZE / 8], live: false }
    }
    /// # Safety
    ///
    /// `this` points to a live `object_store::Collection`.
    unsafe fn fill(&mut self, this: *const u8) -> *mut u8 {
        // SAFETY: the caller guarantees the pointers (see `# Safety`).
        unsafe {
            as_results(self.ptr(), this);
            self.live = true;
            self.ptr()
        }
    }
    fn ptr(&mut self) -> *mut u8 {
        self.buf.as_mut_ptr().cast()
    }
}
impl Drop for ResultsTemp {
    fn drop(&mut self) {
        if self.live {
            self.live = false;
            // SAFETY: `live` means the buffer holds a constructed `Results`.
            unsafe { results_dtor(self.ptr()) }
        }
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`. `keypaths` points to a live object of its C++ type.
#[export_name = "_ZNK5realm12object_store10Collection4sortERKSt6vectorISt4pairINSt7__cxx1112basic_stringIcSt11char_traitsIcESaIcEEEbESaISA_EE"]
pub unsafe extern "C-unwind" fn collection_sort_keypaths(ret: *mut u8, this: *const u8, keypaths: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = ResultsTemp::new();
        let rp = r.fill(this);
        results_sort_keypaths(ret, rp, keypaths.cast());
        ret
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection8snapshotEv"]
pub unsafe extern "C-unwind" fn collection_snapshot(ret: *mut u8, this: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = ResultsTemp::new();
        let rp = r.fill(this);
        results_snapshot(ret, rp);
        ret
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection3maxENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn collection_max(ret: *mut u8, this: *const u8, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = ResultsTemp::new();
        let rp = r.fill(this);
        results_max(ret.cast(), rp, col);
        ret
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection3minENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn collection_min(ret: *mut u8, this: *const u8, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = ResultsTemp::new();
        let rp = r.fill(this);
        results_min(ret.cast(), rp, col);
        ret
    }
}

/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection7averageENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn collection_average(ret: *mut u8, this: *const u8, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = ResultsTemp::new();
        let rp = r.fill(this);
        results_average(ret.cast(), rp, col);
        ret
    }
}

/// `Mixed sum(ColKey) const`: `*as_results().sum(col)` (the optional is not
/// checked).
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`.
#[export_name = "_ZNK5realm12object_store10Collection3sumENS_6ColKeyE"]
pub unsafe extern "C-unwind" fn collection_sum(ret: *mut u8, this: *const u8, col: i64) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let mut r = ResultsTemp::new();
        let rp = r.fill(this);
        let mut opt = [0u64; L::Mixed_SIZE / 8 + 1];
        results_sum(opt.as_mut_ptr().cast(), rp, col);
        core::ptr::copy_nonoverlapping(opt.as_ptr().cast::<u8>(), ret, L::Mixed_SIZE);
        ret
    }
}

// ---------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------

/// `m_notifier = std::make_shared<_impl::ListNotifier>(m_realm, *m_coll_base, m_type)`
/// and `RealmCoordinator::register_notifier(m_notifier)`.
///
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
unsafe fn create_notifier(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        struct Block(*mut u8);
        impl Drop for Block {
            fn drop(&mut self) {
                // SAFETY: the guard is armed only while it owns what it releases.
                unsafe { operator_delete(self.0, NOTIFIER_BLOCK) }
            }
        }
        let src = coll(this);
        let block = Block(operator_new(NOTIFIER_BLOCK));
        let ty = *f::<u16>(this, TYPE) as u32;
        *f::<u64>(block.0, 8) = SP_COUNTS_ONE;
        *f::<*const u8>(block.0, 0) = (&raw const VT_SP_NOTIFIER as *const u8).add(16);
        let notifier = block.0.add(16);
        {
            let mut r = SpTemp([0, 0]);
            sp_copy(&mut r.0, f(this, REALM));
            list_notifier_ctor(notifier, &mut r.0, src, ty);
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

/// `NotificationToken add_notification_callback(CollectionChangeCallback, std::optional<KeyPathArray>) &`:
/// a notifier whose callbacks were all removed is replaced.
///
/// # Safety
///
/// `ret` is writable storage for the result. `this` points to a live `object_store::Collection`. `callback` points to a live object of its C++ type. `key_paths` points to a live object of its C++ type.
#[export_name = "_ZNR5realm12object_store10Collection25add_notification_callbackENS_24CollectionChangeCallbackESt8optionalISt6vectorIS4_ISt4pairINS_8TableKeyENS_6ColKeyEESaIS8_EESaISA_EEE"]
pub unsafe extern "C-unwind" fn collection_add_notification_callback(
    ret: *mut u8,
    this: *mut u8,
    callback: *mut [usize; 2],
    key_paths: *mut OptKeyPathsRepr,
) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        verify_attached(this);
        crate::object_store::shared_realm::verify_notifications_available(realm(this), 1);
        let h: *mut [usize; 2] = f(this, NOTIFIER);
        let n = (*h)[0] as *const u8;
        if !n.is_null() && *n.add(NOTIFIER_HAVE_CALLBACKS) == 0 {
            handle_reset(h);
        }
        if (*h)[0] == 0 {
            create_notifier(this);
        }
        token_for_new_callback(ret, h, callback, key_paths)
    }
}

// ---------------------------------------------------------------------------
// _Sp_counted_ptr_inplace<ListNotifier>
// ---------------------------------------------------------------------------

#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED2Ev"]
pub extern "C" fn sp_notifier_d2(_this: *mut u8) {}
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED1Ev"]
pub extern "C" fn sp_notifier_d1(_this: *mut u8) {}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EED0Ev"]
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
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_disposeEv"]
pub unsafe extern "C-unwind" fn sp_notifier_dispose(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        let obj = this.add(16);
        vslot::<unsafe extern "C-unwind" fn(*mut u8)>(obj, 0)(obj)
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE10_M_destroyEv"]
pub unsafe extern "C" fn sp_notifier_destroy(this: *mut u8) {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        operator_delete(this, NOTIFIER_BLOCK);
    }
}
/// # Safety
///
/// `this` points to a live `object_store::Collection`. `ti` is the exception's typeinfo.
#[export_name = "_ZNSt23_Sp_counted_ptr_inplaceIN5realm5_impl12ListNotifierESaIvELN9__gnu_cxx12_Lock_policyE2EE14_M_get_deleterERKSt9type_info"]
pub unsafe extern "C" fn sp_notifier_get_deleter(this: *mut u8, ti: *const u8) -> *mut u8 {
    // SAFETY: the caller guarantees the pointers (see `# Safety`).
    unsafe {
        crate::object_store::scheduler::realm_rs_sched_sp_get_deleter(this, ti)
    }
}
