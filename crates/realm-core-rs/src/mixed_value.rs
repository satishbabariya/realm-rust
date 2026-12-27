//! What a `Mixed` holds, as an enum.

#![deny(unsafe_op_in_unsafe_fn)]
#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]

use core::slice;

use crate::abi::decimal::Decimal128;
use crate::object_id::ObjectIdV;
use crate::types::{data_type, Mixed, ObjLink, Timestamp};
use crate::uuid::UuidV;

/// The value of a `Mixed`, which it borrows.
#[derive(Clone, Copy)]
pub(crate) enum MixedValue<'a> {
    Null,
    Int(i64),
    Bool(bool),
    Float(f32),
    Double(f64),
    String(&'a [u8]),
    Binary(&'a [u8]),
    Timestamp(Timestamp),
    Decimal(Decimal128),
    ObjectId(ObjectIdV),
    Uuid(UuidV),
    /// The key of an object, without its table.
    Link,
    TypedLink(ObjLink),
    /// The ref of a list or a dictionary.
    Collection,
}

impl<'a> MixedValue<'a> {
    /// # Safety
    /// The data of a string or a binary must be readable, and not change, during `'a`.
    pub(crate) unsafe fn of(mixed: &'a Mixed) -> Self {
        let [a, b] = mixed.w;
        let bytes = || match b {
            0 => &[][..],
            // SAFETY: same contract.
            _ => unsafe { slice::from_raw_parts(a as *const u8, b as usize) },
        };
        match mixed.data_type() {
            -1 => MixedValue::Null,
            data_type::INT => MixedValue::Int(a as i64),
            data_type::BOOL => MixedValue::Bool(a as u8 != 0),
            data_type::FLOAT => MixedValue::Float(f32::from_bits(a as u32)),
            data_type::DOUBLE => MixedValue::Double(f64::from_bits(a)),
            data_type::STRING => MixedValue::String(bytes()),
            data_type::BINARY => MixedValue::Binary(bytes()),
            data_type::TIMESTAMP => MixedValue::Timestamp(Timestamp {
                seconds: a as i64,
                nanoseconds: b as i32,
                is_null: (b >> 32) as u8 != 0,
            }),
            data_type::DECIMAL => MixedValue::Decimal(Decimal128 { w: [a, b] }),
            data_type::OBJECT_ID => {
                let mut bytes = [0; 12];
                bytes.copy_from_slice(&mixed.payload_bytes()[..12]);
                MixedValue::ObjectId(ObjectIdV { bytes })
            }
            data_type::UUID => MixedValue::Uuid(UuidV { bytes: mixed.payload_bytes() }),
            data_type::LINK => MixedValue::Link,
            data_type::TYPED_LINK => MixedValue::TypedLink(ObjLink::from_payload([a, b])),
            _ => MixedValue::Collection,
        }
    }
}
