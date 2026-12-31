//! The values of the C API, and what `object-store/c_api/conversion.hpp` and `c_api/util.hpp` do with them:
//! `from_capi(realm_value_t)`, `to_capi(Mixed)`, `schema_for_table`,
//! `type_mismatch` and `check_value_assignable`.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use crate::abi::decimal::Decimal128;
use crate::object_id::ObjectId;
use crate::parser::driver::QueryArg;
use crate::table::aggregates::{mixed_decimal, mixed_double, mixed_float};
use crate::terminate::terminate;
use crate::throw::{throw_foreign, Class};
use crate::types::{data_type, Mixed, ObjLink, Timestamp};
use crate::uuid::Uuid;

/// The bytes of a `realm::StringData` or `realm::BinaryData`, or `None` for null, whose address is null.
///
/// # Safety
/// `data` must be null or readable for `size` bytes, which must not change during `'a`.
#[inline]
pub(super) unsafe fn bytes_at<'a>(data: *const u8, size: usize) -> Option<&'a [u8]> {
    // SAFETY: the pointer is not null; the rest is the same contract.
    (!data.is_null()).then(|| unsafe { core::slice::from_raw_parts(data, size) })
}

/// `realm_string_t` or `realm_binary_t`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RealmBytes {
    pub(crate) data: *const u8,
    pub(crate) size: usize,
}

impl RealmBytes {
    fn new(bytes: &[u8]) -> Self {
        RealmBytes { data: bytes.as_ptr(), size: bytes.len() }
    }
}

/// `realm_timestamp_t`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RealmTimestamp {
    seconds: i64,
    nanoseconds: i32,
}

/// `realm_link_t`
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RealmLink {
    pub(crate) target_table: u32,
    pub(crate) target: i64,
}

impl From<ObjLink> for RealmLink {
    fn from(link: ObjLink) -> Self {
        RealmLink { target_table: link.table, target: link.key }
    }
}

/// The union in a `realm_value_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) union Payload {
    integer: i64,
    boolean: u8,
    /// A string or a binary.
    pub(crate) bytes: RealmBytes,
    timestamp: RealmTimestamp,
    fnum: f32,
    dnum: f64,
    decimal128: [u64; 2],
    object_id: [u8; 12],
    uuid: [u8; 16],
    pub(crate) link: RealmLink,
}

/// `realm_value_t`. The caller sets only the part of the union for the type.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RealmValue {
    pub(crate) value: Payload,
    pub(crate) ty: u32,
}
const _: () = assert!(size_of::<RealmValue>() == 24 && core::mem::offset_of!(RealmValue, ty) == 0x10);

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

const CONVERSION_HPP: &str = cpp_file!("/object-store/c_api/conversion.hpp");

/// `REALM_TERMINATE(msg)` at `conversion.hpp:line`.
#[cold]
pub(crate) fn conversion_terminate(msg: &core::ffi::CStr, line: i64) -> ! {
    terminate(msg, CONVERSION_HPP, line)
}

/// `from_capi(realm_value_t)`. A string or a binary without an address, the floats and decimals that stand for null, and a link
/// without a table or an object give null.
///
/// # Safety
/// The part of the union for the type must have a value. The bytes of a string or a binary must be readable, and not
/// change, during `'a`.
pub(crate) unsafe fn from_capi<'a>(value: RealmValue) -> Mixed<'a> {
    let RealmValue { value, ty } = value;
    // SAFETY: same contract.
    unsafe {
        match ty {
            RLM_TYPE_NULL => Mixed::Null,
            RLM_TYPE_INT => Mixed::Int(value.integer),
            RLM_TYPE_BOOL => Mixed::Bool(value.boolean != 0),
            RLM_TYPE_STRING => Mixed::text(bytes_at(value.bytes.data, value.bytes.size)),
            RLM_TYPE_BINARY => Mixed::binary(bytes_at(value.bytes.data, value.bytes.size)),
            RLM_TYPE_TIMESTAMP => {
                let RealmTimestamp { seconds, nanoseconds } = value.timestamp;
                Mixed::Timestamp(Timestamp { seconds, nanoseconds })
            }
            RLM_TYPE_FLOAT => mixed_float(value.fnum),
            RLM_TYPE_DOUBLE => mixed_double(value.dnum),
            RLM_TYPE_DECIMAL128 => mixed_decimal(&Decimal128 { w: value.decimal128 }),
            RLM_TYPE_OBJECT_ID => Mixed::ObjectId(ObjectId(value.object_id)),
            RLM_TYPE_LINK => Mixed::from_link(ObjLink::new(value.link.target, value.link.target_table)),
            RLM_TYPE_UUID => Mixed::Uuid(Uuid(value.uuid)),
            RLM_TYPE_LIST => Mixed::List(None),
            RLM_TYPE_DICTIONARY => Mixed::Dictionary(None),
            _ => conversion_terminate(c"Invalid realm_value_t", 152),
        }
    }
}

/// `realm_query_arg_t`
#[repr(C)]
pub struct RawArg {
    nb_args: usize,
    is_list: bool,
    arg: *const RealmValue,
}
const _: () = assert!(size_of::<RawArg>() == 0x18 && core::mem::offset_of!(RawArg, arg) == 0x10);

/// `std::vector<Mixed>::max_size()`.
const MIXED_VEC_MAX: usize = isize::MAX as usize / size_of::<Mixed>();

impl RawArg {
    /// Throws for a list that is too long. In contrast to [`from_capi`], what stands for the null of a type keeps
    /// that type.
    ///
    /// # Safety
    /// There must be `nb_args` values, or one if this is not a list. For each, the contract of [`from_capi`] holds.
    pub(crate) unsafe fn read<'a>(&self) -> QueryArg<'a> {
        // SAFETY: same contract. This is only for the values of the argument.
        let read_one = |RealmValue { value, ty }: RealmValue| unsafe {
            QueryArg::of(match ty {
                RLM_TYPE_STRING if value.bytes.data.is_null() => return QueryArg::null_of(data_type::STRING),
                RLM_TYPE_BINARY if value.bytes.data.is_null() => return QueryArg::null_of(data_type::BINARY),
                RLM_TYPE_FLOAT => Mixed::Float(value.fnum),
                RLM_TYPE_DOUBLE => Mixed::Double(value.dnum),
                RLM_TYPE_DECIMAL128 => Mixed::Decimal(Decimal128 { w: value.decimal128 }),
                RLM_TYPE_LINK => Mixed::TypedLink(ObjLink::new(value.link.target, value.link.target_table)),
                ty if ty > RLM_TYPE_DICTIONARY => return QueryArg::unsupported(),
                ty => from_capi(RealmValue { value, ty }),
            })
        };
        if !self.is_list {
            // SAFETY: there is one value.
            return read_one(unsafe { self.arg.read() });
        }
        if self.nb_args > MIXED_VEC_MAX {
            throw_foreign(Class::StdLogicError, b"vector::reserve")
        }
        // SAFETY: a list has `nb_args` values.
        let values = (0..self.nb_args).map(|ndx| unsafe { self.arg.add(ndx).read() });
        // SAFETY: same contract.
        QueryArg::of_list(values.clone().next().map(read_one), values.map(|value| unsafe { from_capi(value) }).collect())
    }
}

/// `to_capi(Mixed)`. A set, which C++ gives no type, is null.
pub(crate) fn to_capi(value: &Mixed) -> RealmValue {
    let (value, ty) = match *value {
        Mixed::Null | Mixed::Set(_) | Mixed::TypeOfValue(_) => (Payload { decimal128: [0; 2] }, RLM_TYPE_NULL),
        Mixed::Int(integer) => (Payload { integer }, RLM_TYPE_INT),
        Mixed::Bool(value) => (Payload { boolean: value.into() }, RLM_TYPE_BOOL),
        Mixed::String(text) => (Payload { bytes: RealmBytes::new(text) }, RLM_TYPE_STRING),
        Mixed::Binary(data) => (Payload { bytes: RealmBytes::new(data) }, RLM_TYPE_BINARY),
        Mixed::Timestamp(Timestamp { seconds, nanoseconds }) => {
            (Payload { timestamp: RealmTimestamp { seconds, nanoseconds } }, RLM_TYPE_TIMESTAMP)
        }
        Mixed::Float(fnum) => (Payload { fnum }, RLM_TYPE_FLOAT),
        Mixed::Double(dnum) => (Payload { dnum }, RLM_TYPE_DOUBLE),
        Mixed::Decimal(value) => (Payload { decimal128: value.w }, RLM_TYPE_DECIMAL128),
        Mixed::Link(_) => conversion_terminate(c"Not implemented yet", 205),
        Mixed::ObjectId(id) => (Payload { object_id: id.0 }, RLM_TYPE_OBJECT_ID),
        Mixed::TypedLink(link) => (Payload { link: link.into() }, RLM_TYPE_LINK),
        Mixed::Uuid(id) => (Payload { uuid: id.0 }, RLM_TYPE_UUID),
        Mixed::List(_) => (Payload { decimal128: [0; 2] }, RLM_TYPE_LIST),
        Mixed::Dictionary(_) => (Payload { decimal128: [0; 2] }, RLM_TYPE_DICTIONARY),
    };
    RealmValue { value, ty }
}
