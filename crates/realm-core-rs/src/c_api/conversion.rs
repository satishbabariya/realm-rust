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
use crate::db::p_bytes;
use crate::table_ref::TableRefRepr;
use crate::decimal128::is_null as decimal_is_null;
use crate::object_store::collection::Collection;
use crate::object_store::object_schema::ObjectSchema;
use crate::object_store::shared_realm::{read_group, schema_of};
use crate::table_ref::{const_table_ref_arrow, table_ref_deref};
use crate::terminate::terminate;
use crate::error_codes::code;
use crate::throw::{throw_format, Class};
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
/// `realm` must be a live `Realm`, whose schema does not change during `'a`.
pub(crate) unsafe fn schema_for_table<'a>(realm: *mut u8, key: u32) -> &'a ObjectSchema {
    // SAFETY: same contract.
    let schema = unsafe {
        let _ = crate::transaction::group_get_table(read_group(realm), key); // Throws
        schema_of(realm)
    };
    schema.find_table(key).unwrap_or_else(|| crate::group::throw_no_such_table())
}

/// Throws an exception about a property. The format has the names of the class and the property.
///
/// # Safety
/// `realm` must be a live `Realm`, and `table` a [`Table`] of it, with the column.
unsafe fn throw_property_error(realm: *mut u8, table: *const u8, col: i64, code: i32, format: &core::ffi::CStr) -> ! {
    // SAFETY: same contract.
    let table = unsafe { Table::from_ptr(table) };
    // SAFETY: same contract.
    let class = unsafe { schema_for_table(realm, table.key()) }; // Throws
    // SAFETY: the name is one in the table, which does not change here.
    let column = unsafe { table.column_name(col).as_bytes() }.unwrap_or_default(); // Throws
    throw_format(Class::InvalidArgument, code, format, &[p_bytes(&class.name), p_bytes(column)])
}

/// `void report_type_mismatch(const SharedRealm&, const Table&, ColKey)` (util.hpp:48)
///
/// # Safety
/// `realm` must be a live `Realm`, and `table` a [`Table`] of it, with the column.
#[cold]
pub(crate) unsafe fn report_type_mismatch(realm: *mut u8, table: *const u8, col: i64) -> ! {
    // SAFETY: same contract.
    unsafe { throw_property_error(realm, table, col, code::TypeMismatch, c"Type mismatch for property '%1.%2'.") }
}

/// Why a column cannot have a value.
#[derive(Clone, Copy)]
enum Mismatch {
    NotNullable,
    Type,
}

/// # Safety
/// `table` must be a [`Table`] with the column.
unsafe fn find_mismatch(table: *const u8, col: i64, val: &M) -> Option<Mismatch> {
    if val.m_type == M_NULL {
        return (col & COL_ATTR_NULLABLE == 0).then_some(Mismatch::NotNullable);
    }
    let col_type = ((col >> COL_TYPE_SHIFT) & COL_TYPE_MASK) as u32;
    let val_type = val.m_type - 1;
    let is_type_ok = match (val_type, col_type) {
        (_, COL_TYPE_MIXED) => true,
        // It must link to the table of the column
        (T_TYPED_LINK, COL_TYPE_LINK) => {
            // SAFETY: same contract. The reference is to the table that the links go to.
            let target = unsafe {
                let target = table_get_link_target(Table::from_ptr(table), col); // Throws
                Table::from_ptr(const_table_ref_arrow(&target)).key()
            };
            target == val.w[1] as u32
        }
        _ => val_type == col_type,
    };
    (!is_type_ok).then_some(Mismatch::Type)
}

/// `check_value_assignable(const SharedRealm&, const Table&, ColKey, Mixed)` (util.hpp:57): throws if the column cannot
/// have the value.
///
/// # Safety
/// `realm` must be a live `Realm`, and `table` a [`Table`] of it, with the column.
pub(crate) unsafe fn check_value_assignable_in(realm: *mut u8, table: *const u8, col: i64, val: &M) {
    // SAFETY: same contract.
    unsafe {
        match find_mismatch(table, col, val) {
            None => {}
            Some(Mismatch::Type) => report_type_mismatch(realm, table, col), // Throws
            Some(Mismatch::NotNullable) => {
                let format = c"Invalid null value for non-nullable property '%1.%2'.";
                throw_property_error(realm, table, col, code::PropertyNotNullable, format) // Throws
            }
        }
    }
}

/// Calls the function with the realm, the table and the column of a collection.
fn with_column<R>(collection: &Collection, f: impl FnOnce(*mut u8, *const u8, i64) -> R) -> R {
    let table = collection.parent_table_key(); // Throws
    let realm = collection.realm().get();
    // SAFETY: an attached accessor has a live realm, with the table and the column of the collection.
    unsafe {
        let table = crate::transaction::group_get_table(read_group(realm), table); // Throws
        let table_ref = TableRefRepr { table: table.table, version: table.version };
        let col = collection.parent_column_key(); // Throws
        f(realm, table_ref_deref(&table_ref), col) // Throws
    }
}

/// `check_value_assignable(const object_store::Collection&, Mixed)`: throws if the collection cannot have this value.
pub(crate) fn check_value_assignable(collection: &Collection, val: &M) {
    // SAFETY: these are the realm, and the table and the column in it.
    with_column(collection, |realm, table, col| unsafe { check_value_assignable_in(realm, table, col, val) }) // Throws
}

/// Whether the collection can have this value.
pub(crate) fn is_value_assignable(collection: &Collection, val: &M) -> bool {
    with_column(collection, |realm, table, col| {
        // SAFETY: as above.
        let is_assignable = unsafe { find_mismatch(table, col, val) }.is_none(); // Throws
        if !is_assignable {
            // SAFETY: as above.
            unsafe { schema_for_table(realm, Table::from_ptr(table).key()) }; // Throws if the schema does not have the class
        }
        is_assignable
    })
}
