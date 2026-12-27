//! The header-inline helpers of `object-store/c_api/conversion.hpp` and
//! `c_api/util.hpp` that the collection entry points share:
//! `from_capi(realm_value_t)`, `to_capi(Mixed)`, `schema_for_table`,
//! `report_type_mismatch` and `check_value_assignable`.
//!
//! Every C API object that uses them instantiates its own copies (the
//! oracle emits `schema_for_table` and `report_type_mismatch` as weak
//! out-of-line functions in each of them), so they are crate-private here:
//! exporting them would make the crate their first definer and strong
//! references to them would pull unported objects into a link.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::table::Table;
use crate::abi::layout as L;
use crate::collection_parent::M;
use crate::cxx::PendingException;
use crate::db::{p_bytes, LocalString, Printable};
use crate::table_ref::TableRefRepr;
use crate::decimal128::is_null as decimal_is_null;
use crate::object_store::schema::schema_find_key_const as schema_find_key;
use crate::object_store::shared_realm::read_group as realm_read_group;
use crate::table_ref::{const_table_ref_arrow, table_ref_deref};
use crate::terminate::terminate;
use crate::table::columns::get_link_target as table_get_link_target;

/// `realm_value_t`: a 16-byte union, then `realm_value_type_e type` at 0x10.
/// A C caller initializes only the active member, so the payload and the
/// tail padding are `MaybeUninit` and `from_capi` reads only the bytes of
/// the member `type` selects.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RealmValue {
    pub u: core::mem::MaybeUninit<[u64; 2]>,
    pub ty: u32,
    pub _pad: core::mem::MaybeUninit<u32>,
}
const _: () = assert!(core::mem::size_of::<RealmValue>() == 24 && core::mem::offset_of!(RealmValue, ty) == 0x10);

// realm_value_type_e
pub(crate) const RLM_TYPE_NULL: u32 = 0;
pub(crate) const RLM_TYPE_INT: u32 = 1;
pub(crate) const RLM_TYPE_BOOL: u32 = 2;
pub(crate) const RLM_TYPE_STRING: u32 = 3;
pub(crate) const RLM_TYPE_BINARY: u32 = 4;
pub(crate) const RLM_TYPE_TIMESTAMP: u32 = 5;
pub(crate) const RLM_TYPE_FLOAT: u32 = 6;
pub(crate) const RLM_TYPE_DOUBLE: u32 = 7;
pub(crate) const RLM_TYPE_DECIMAL128: u32 = 8;
pub(crate) const RLM_TYPE_OBJECT_ID: u32 = 9;
pub(crate) const RLM_TYPE_LINK: u32 = 10;
pub(crate) const RLM_TYPE_UUID: u32 = 11;
pub(crate) const RLM_TYPE_LIST: u32 = 12;
pub(crate) const RLM_TYPE_DICTIONARY: u32 = 13;

// `Mixed::m_type` values (`DataType + 1`, 0 = null).
const M_NULL: u32 = 0;
const M_INT: u32 = 1;
const M_BOOL: u32 = 2;
const M_STRING: u32 = 3;
const M_BINARY: u32 = 5;
const M_TIMESTAMP: u32 = 9;
const M_FLOAT: u32 = 10;
const M_DOUBLE: u32 = 11;
const M_DECIMAL: u32 = 12;
const M_OBJECT_ID: u32 = 16;
const M_TYPED_LINK: u32 = 17;
const M_UUID: u32 = 18;
const M_LIST: u32 = 20;
const M_DICTIONARY: u32 = 22;

// `DataType` values (`m_type - 1`) as `to_capi` switches on them.
const T_INT: u32 = 0;
const T_BOOL: u32 = 1;
const T_STRING: u32 = 2;
const T_BINARY: u32 = 4;
const T_MIXED: u32 = 6;
const T_TIMESTAMP: u32 = 8;
const T_FLOAT: u32 = 9;
const T_DOUBLE: u32 = 10;
const T_DECIMAL: u32 = 11;
const T_LINK: u32 = 12;
const T_OBJECT_ID: u32 = 15;
const T_TYPED_LINK: u32 = 16;
const T_UUID: u32 = 17;
const T_LIST: u32 = 19;
const T_DICTIONARY: u32 = 21;

/// `null::is_null_float` bit patterns.
const NULL_FLOAT_BITS: u32 = 0x7fc0_00aa;
const NULL_DOUBLE_BITS: u64 = 0x7ff8_0000_0000_00aa;
/// `TableKey()` / `ObjKey()` values.
const NULL_TABLE_KEY: u32 = 0x7fff_ffff;
const NULL_OBJ_KEY: u64 = u64::MAX;

/// `ColKey`: nullable attribute bit, and the column type field.
const COL_ATTR_NULLABLE: i64 = 0x0400_0000;
const COL_TYPE_SHIFT: u32 = 16;
const COL_TYPE_MASK: i64 = 0x3f;
const COL_TYPE_MIXED: u32 = 6;
const COL_TYPE_LINK: u32 = 12;

/// `Realm::m_schema` (a `std::vector<ObjectSchema>`: begin, end).
const REALM_SCHEMA: usize = 0x1b0;
const REALM_SCHEMA_END: usize = REALM_SCHEMA + 8;
/// `Collection::m_realm`.
const COLLECTION_REALM: usize = 0x08;

const CONVERSION_HPP: &str = concat!(env!("REALM_UPSTREAM_SRC"), "/object-store/c_api/conversion.hpp\0");


/// `REALM_TERMINATE(msg)` at `conversion.hpp:line`.
///
/// # Safety
///
/// `msg` is NUL-terminated.
#[cold]
pub(crate) unsafe fn conversion_terminate(msg: &'static [u8], line: i64) -> ! {
    // SAFETY: the caller guarantees the terminator; the file name is a NUL-terminated literal.
    unsafe {
        let mut none = [0usize; 2];
        terminate(msg.as_ptr(), CONVERSION_HPP.as_ptr(), line, &mut none)
    }
}

#[inline]
fn mixed(m_type: u32, w0: u64, w1: u64) -> M {
    M { m_type, _pad: 0, w: [w0, w1] }
}

/// `Mixed from_capi(realm_value_t)` (conversion.hpp:121). The `Mixed`
/// constructors turn a null string/binary, the null float/double bit
/// patterns, a null `Decimal128` and a link with a null table or object key
/// into `Mixed()`.
///
/// # Safety
///
/// The member of `v.u` that `v.ty` selects is initialised (the C caller's
/// contract); a string or binary's data pointer is null or valid for its size.
pub(crate) unsafe fn from_capi(v: RealmValue) -> M {
    let p = v.u.as_ptr() as *const u8;
    // SAFETY: (both readers) `off` + width stays inside the 16-byte payload,
    // and the caller guarantees the member `v.ty` selects is initialised;
    // each arm reads only that member's bytes.
    let u64_at = |off: usize| unsafe { (p.add(off) as *const u64).read_unaligned() };
    // SAFETY: as above.
    let u32_at = |off: usize| unsafe { (p.add(off) as *const u32).read_unaligned() as u64 };
    match v.ty {
        RLM_TYPE_NULL => M::NULL,
        RLM_TYPE_INT => mixed(M_INT, u64_at(0), 0),
        // SAFETY: a bool member initialises byte 0.
        RLM_TYPE_BOOL => mixed(M_BOOL, unsafe { *p } as u64, 0),
        // realm_string_t / realm_binary_t { data, size }
        RLM_TYPE_STRING | RLM_TYPE_BINARY => {
            let data = u64_at(0);
            if data == 0 {
                M::NULL
            } else {
                mixed(if v.ty == RLM_TYPE_STRING { M_STRING } else { M_BINARY }, data, u64_at(8))
            }
        }
        // Timestamp(seconds, nanoseconds): m_is_null (byte 0x14) false.
        RLM_TYPE_TIMESTAMP => mixed(M_TIMESTAMP, u64_at(0), u32_at(8)),
        RLM_TYPE_FLOAT if u32_at(0) as u32 == NULL_FLOAT_BITS => M::NULL,
        RLM_TYPE_FLOAT => mixed(M_FLOAT, u32_at(0), 0),
        RLM_TYPE_DOUBLE if u64_at(0) == NULL_DOUBLE_BITS => M::NULL,
        RLM_TYPE_DOUBLE => mixed(M_DOUBLE, u64_at(0), 0),
        RLM_TYPE_DECIMAL128 => {
            let w = [u64_at(0), u64_at(8)];
            if decimal_is_null(&crate::abi::decimal::Decimal128 { w }) {
                M::NULL
            } else {
                mixed(M_DECIMAL, w[0], w[1])
            }
        }
        // ObjectId(const ObjectIdBytes&): the 12 bytes.
        RLM_TYPE_OBJECT_ID => mixed(M_OBJECT_ID, u64_at(0), u32_at(8)),
        // realm_link_t { target_table (u32), target (i64 at 8) }
        RLM_TYPE_LINK => {
            let table = u32_at(0) as u32;
            let key = u64_at(8);
            if table == NULL_TABLE_KEY || key == NULL_OBJ_KEY {
                M::NULL
            } else {
                mixed(M_TYPED_LINK, key, table as u64)
            }
        }
        RLM_TYPE_UUID => mixed(M_UUID, u64_at(0), u64_at(8)),
        RLM_TYPE_LIST => mixed(M_LIST, 0, 0),
        RLM_TYPE_DICTIONARY => mixed(M_DICTIONARY, 0, 0),
        // SAFETY: the message is NUL-terminated.
        _ => unsafe { conversion_terminate(b"Invalid realm_value_t\0", 152) },
    }
}

/// `realm_value_t to_capi(Mixed)` (conversion.hpp:155). A type with no case
/// (`Set`, the unused type numbers) leaves `type` unset; it reads as
/// `RLM_TYPE_NULL` here.
pub(crate) fn to_capi(m: &M) -> RealmValue {
    let mut v = CapiOut { u: [0; 2], ty: RLM_TYPE_NULL };
    if m.m_type != M_NULL {
        to_capi_fill(m, &mut v);
    }
    RealmValue { u: core::mem::MaybeUninit::new(v.u), ty: v.ty, _pad: core::mem::MaybeUninit::new(0) }
}

/// `to_capi`'s result before it becomes a `RealmValue`.
struct CapiOut {
    u: [u64; 2],
    ty: u32,
}

fn to_capi_fill(m: &M, v: &mut CapiOut) {
    let [a, b] = m.w;
    match m.m_type - 1 {
        T_INT => {
            v.ty = RLM_TYPE_INT;
            v.u[0] = a;
        }
        T_BOOL => {
            v.ty = RLM_TYPE_BOOL;
            v.u[0] = a & 0xff;
        }
        T_STRING => {
            v.ty = RLM_TYPE_STRING;
            v.u = [a, b];
        }
        T_BINARY => {
            v.ty = RLM_TYPE_BINARY;
            v.u = [a, b];
        }
        T_TIMESTAMP => {
            v.ty = RLM_TYPE_TIMESTAMP;
            v.u = [a, b & 0xffff_ffff];
        }
        T_FLOAT => {
            v.ty = RLM_TYPE_FLOAT;
            v.u[0] = a & 0xffff_ffff;
        }
        T_DOUBLE => {
            v.ty = RLM_TYPE_DOUBLE;
            v.u[0] = a;
        }
        T_DECIMAL => {
            v.ty = RLM_TYPE_DECIMAL128;
            v.u = [a, b];
        }
        // SAFETY: the message is NUL-terminated.
        T_LINK => unsafe { conversion_terminate(b"Not implemented yet\0", 205) },
        T_OBJECT_ID => {
            v.ty = RLM_TYPE_OBJECT_ID;
            let mut id = [0u8; 12];
            id[..8].copy_from_slice(&a.to_le_bytes());
            id[8..].copy_from_slice(&(b as u32).to_le_bytes());
            let bytes = crate::object_id::to_bytes(&crate::object_id::ObjectIdV { bytes: id });
            let mut w = [0u8; 16];
            w[..12].copy_from_slice(&bytes.bytes);
            v.u = [u64::from_le_bytes(w[..8].try_into().unwrap()), u64::from_le_bytes(w[8..].try_into().unwrap())];
        }
        T_TYPED_LINK => {
            // realm_link_t { target_table (u32), target (i64 at 8) }
            v.ty = RLM_TYPE_LINK;
            v.u = [b & 0xffff_ffff, a];
        }
        T_UUID => {
            v.ty = RLM_TYPE_UUID;
            v.u = [a, b];
        }
        // SAFETY: the message is NUL-terminated.
        T_MIXED => unsafe { conversion_terminate(b"Invalid Mixed value type\0", 227) },
        T_LIST => v.ty = RLM_TYPE_LIST,
        T_DICTIONARY => v.ty = RLM_TYPE_DICTIONARY,
        _ => {}
    }
}

/// `const ObjectSchema& schema_for_table(const std::shared_ptr<Realm>&, TableKey)`
/// (util.hpp:34): validate the key through `Group::get_table`, then
/// `realm->schema().find(key)`, `NoSuchTable` if absent.
///
/// # Safety
///
/// `realm` points to a live `Realm`.
pub(crate) unsafe fn schema_for_table(realm: *mut u8, key: u32) -> *const u8 {
    // SAFETY: the caller guarantees the realm; its schema vector is at REALM_SCHEMA.
    unsafe {
        let g = realm_read_group(realm);
        let _ = crate::transaction::group_get_table(g, key);
        let it = schema_find_key(realm.add(REALM_SCHEMA), key);
        if it == *(realm.add(REALM_SCHEMA_END) as *const *const u8) {
            crate::group::throw_no_such_table();
        }
        it
    }
}

/// `throw E{schema.name, table.get_column_name(col_key)}` for `NotNullable`
/// and `PropertyTypeMismatch` (`InvalidArgument(code, util::format(fmt,
/// object_type, property_name))` plus the vtable). The exception is
/// allocated after `schema_for_table` and before the column name is read.
///
/// # Safety
///
/// `realm` points to a live `Realm`; `table` to a live `Table` with column
/// `col`; `vtable`, `ti` and `d1` belong to one InvalidArgument subclass of
/// `Exception_SIZE` bytes.
unsafe fn throw_property_error(
    realm: *mut u8,
    table: *const u8,
    col: i64,
    code: i32,
    fmt: &core::ffi::CStr,
    vtable: *const u8,
    ti: *const u8,
    d1: unsafe extern "C" fn(*mut u8),
) -> ! {
    // SAFETY: the caller guarantees all pointers; the exception buffer is fresh.
    unsafe {
        let schema = schema_for_table(realm, *(table.add(L::Table_m_key) as *const u32));
        let pe = PendingException::new(L::Exception_SIZE);
        let column = crate::replication::table_get_column_name(table, col);
        let mut args = [p_bytes(crate::serializer::s_bytes(schema)), core::mem::zeroed::<Printable>()];
        crate::to_string::printable_ctor_c1((&raw mut args[1]).cast(), column.data, column.size);
        {
            let mut msg = LocalString::format(fmt, &args);
            let m = msg.bytes();
            crate::exceptions::invalid_argument_c1(pe.ptr(), code, m.len(), m.as_ptr());
            *(pe.ptr() as *mut *const u8) = vtable.wrapping_add(16);
        }
        pe.throw(ti, d1)
    }
}

/// `void report_type_mismatch(const SharedRealm&, const Table&, ColKey)`
/// (util.hpp:48): `throw PropertyTypeMismatch{schema.name, column name}`.
///
/// # Safety
///
/// `realm` points to a live `Realm`; `table` to a live `Table` with column `col`.
#[cold]
pub(crate) unsafe fn report_type_mismatch(realm: *mut u8, table: *const u8, col: i64) -> ! {
    use crate::exceptions::PropertyTypeMismatch as T;
    /// # Safety
    /// `p` points to a live `PropertyTypeMismatch`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: same contract.
        unsafe { T::d1(p) }
    }
    // SAFETY: the caller guarantees the realm, table and column.
    unsafe { throw_property_error(
        realm,
        table,
        col,
        crate::error_codes::code::TypeMismatch,
        c"Type mismatch for property '%1.%2'.",
        T::VTABLE.as_ptr().cast(),
        T::TI.as_ptr().cast(),
        d1,
    ) }
}

/// # Safety
///
/// `realm` points to a live `Realm`; `table` to a live `Table` with column `col`.
#[cold]
unsafe fn throw_not_nullable(realm: *mut u8, table: *const u8, col: i64) -> ! {
    use crate::exceptions::NotNullable as T;
    /// # Safety
    /// `p` points to a live `NotNullable`.
    unsafe extern "C" fn d1(p: *mut u8) {
        // SAFETY: same contract.
        unsafe { T::d1(p) }
    }
    // SAFETY: the caller guarantees the realm, table and column.
    unsafe { throw_property_error(
        realm,
        table,
        col,
        crate::error_codes::code::PropertyNotNullable,
        c"Invalid null value for non-nullable property '%1.%2'.",
        T::VTABLE.as_ptr().cast(),
        T::TI.as_ptr().cast(),
        d1,
    ) }
}

/// `check_value_assignable(const SharedRealm&, const Table&, ColKey, Mixed)`
/// (util.hpp:57): nullability, then the column type (anything goes for
/// `Mixed`; a typed link into a link column must target its table).
///
/// # Safety
///
/// `realm` points to a live `Realm`; `table` to a live `Table` with column `col`.
pub(crate) unsafe fn check_value_assignable_in(realm: *mut u8, table: *const u8, col: i64, val: &M) {
    // SAFETY: the caller guarantees the realm, table and column.
    unsafe {
        if val.m_type == M_NULL {
            if col & COL_ATTR_NULLABLE != 0 {
                return;
            }
            throw_not_nullable(realm, table, col);
        }
        let col_type = ((col >> COL_TYPE_SHIFT) & COL_TYPE_MASK) as u32;
        if col_type == COL_TYPE_MIXED {
            return;
        }
        let val_type = val.m_type - 1;
        if val_type == T_TYPED_LINK && col_type == COL_TYPE_LINK {
            let target = table_get_link_target(Table::from_ptr(table.cast_mut()), col);
            let t = const_table_ref_arrow(&target);
            if *(t.add(L::Table_m_key) as *const u32) != val.w[1] as u32 {
                report_type_mismatch(realm, table, col);
            }
        } else if val_type != col_type {
            report_type_mismatch(realm, table, col);
        }
    }
}

/// `check_value_assignable(const object_store::Collection&, Mixed)`
/// (util.hpp:86): a copy of the collection's realm, its parent table
/// through `read_group().get_table(key)`, its column.
///
/// # Safety
///
/// `coll` points to a live `object_store::Collection`.
pub(crate) unsafe fn check_value_assignable(coll: *const u8, val: &M) {
    // SAFETY: the caller guarantees the collection; its realm shared_ptr is at +8 and is
    // kept alive by the local copy.
    unsafe {
        struct Realm([*mut u8; 2]);
        impl Drop for Realm {
            fn drop(&mut self) {
                if !self.0[1].is_null() {
                    // SAFETY: the local owns the reference added below.
                    unsafe { crate::db::sp_release(self.0[1]) }
                }
            }
        }
        let sp = *(coll.add(COLLECTION_REALM) as *const [*mut u8; 2]);
        if !sp[1].is_null() {
            crate::db::sp_add_ref(sp[1]);
        }
        let realm = Realm(sp);
        let key = crate::object_store::collection::collection_get_parent_table_key(coll);
        let g = realm_read_group(realm.0[0]);
        let t = crate::transaction::group_get_table(g, key);
        let table_ref = TableRefRepr { table: t.table, version: t.version };
        let col = crate::object_store::collection::collection_get_parent_column_key(coll);
        let table = table_ref_deref(&table_ref);
        check_value_assignable_in(realm.0[0], table, col, val);
        drop(realm);
    }
}
