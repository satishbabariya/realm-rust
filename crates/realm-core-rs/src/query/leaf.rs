//! How the values in a leaf of a cluster are read, for each type of column.

use super::cond::Fixed;
use crate::abi::array::ArrayPtr;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::cluster::leaf::Kind;

pub(crate) trait LeafT {
    const KIND: Kind;
    /// The type of the values.
    type V: Copy;
    /// Element `i` of the leaf at `p`.
    ///
    /// # Safety
    /// `p` points to a constructed, initialized leaf of this type; `i` is
    /// less than its size.
    unsafe fn get(p: *const u8, i: usize) -> Self::V;
}

pub(crate) struct LInt;
impl LeafT for LInt {
    const KIND: Kind = Kind::Int;
    type V = i64;
    unsafe fn get(p: *const u8, i: usize) -> i64 {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            ArrayPtr(p.cast_mut()).get(i)
        }
    }
}

/// `ArrayIntNull`: the null value is element 0, values start at 1.
pub(crate) struct LIntNull;
impl LeafT for LIntNull {
    const KIND: Kind = Kind::IntNull;
    type V = Option<i64>;
    unsafe fn get(p: *const u8, i: usize) -> Option<i64> {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            let a = ArrayPtr(p.cast_mut());
            let v = a.get(i + 1);
            if v == a.get(0) {
                None
            } else {
                Some(v)
            }
        }
    }
}

/// `BasicArray<float|double>`: raw values at `m_data`.
pub(crate) struct LFloat;
impl LeafT for LFloat {
    const KIND: Kind = Kind::Float;
    type V = f32;
    unsafe fn get(p: *const u8, i: usize) -> f32 {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            ArrayPtr(p.cast_mut()).data().cast::<f32>().add(i).read_unaligned()
        }
    }
}
pub(crate) struct LDouble;
impl LeafT for LDouble {
    const KIND: Kind = Kind::Double;
    type V = f64;
    unsafe fn get(p: *const u8, i: usize) -> f64 {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            ArrayPtr(p.cast_mut()).data().cast::<f64>().add(i).read_unaligned()
        }
    }
}

pub(crate) struct LBinary;
impl LeafT for LBinary {
    const KIND: Kind = Kind::Binary;
    type V = StringData;
    unsafe fn get(p: *const u8, i: usize) -> StringData {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            let b = crate::array_binary::get(p, i);
            StringData { data: b.data, size: b.size }
        }
    }
}

/// `ArrayBoolNull`: 3 is null.
pub(crate) struct LBoolNull;
impl LeafT for LBoolNull {
    const KIND: Kind = Kind::BoolNull;
    type V = Option<bool>;
    unsafe fn get(p: *const u8, i: usize) -> Option<bool> {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            let v = ArrayPtr(p.cast_mut()).get(i);
            if v == 3 {
                None
            } else {
                Some(v != 0)
            }
        }
    }
}

/// `ArrayTimestamp`: an `ArrayIntNull` of seconds and an `ArrayInteger` of
/// nanoseconds.
pub(crate) struct LTimestamp;
impl LeafT for LTimestamp {
    const KIND: Kind = Kind::Timestamp;
    type V = Timestamp;
    unsafe fn get(p: *const u8, i: usize) -> Timestamp {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            match LIntNull::get(p.add(L::ArrayTimestamp_m_seconds), i) {
                None => Timestamp { seconds: 0, nanoseconds: 0, is_null: true },
                Some(s) => {
                    let ns = ArrayPtr(p.add(L::ArrayTimestamp_m_nanoseconds).cast_mut()).get(i);
                    Timestamp { seconds: s, nanoseconds: ns as i32, is_null: false }
                }
            }
        }
    }
}

pub(crate) struct LDecimal;
impl LeafT for LDecimal {
    const KIND: Kind = Kind::Decimal;
    type V = Decimal128;
    unsafe fn get(p: *const u8, i: usize) -> Decimal128 {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            crate::array_decimal128::get(p.cast_mut(), i)
        }
    }
}

/// `ArrayFixedBytesNull<ObjectId|UUID>`
pub(crate) struct LObjectId;
pub(crate) struct LUuid;
macro_rules! fixed_leaf {
    ($t:ident, $kind:expr, $size:expr, $n:literal, $m:ident) => {
        impl LeafT for $t {
            const KIND: Kind = $kind;
            type V = Option<Fixed<$n>>;
            unsafe fn get(p: *const u8, i: usize) -> Option<Fixed<$n>> {
                use crate::array_fixed_bytes::$m as fb;
                // SAFETY: `LeafT::get`'s contract.
                let r = unsafe {
                    if fb::is_null(p, i) {
                        return None;
                    }
                    fb::get(p, i)
                };
                let mut b = [0u8; 16];
                b[..8].copy_from_slice(&r.lo.to_le_bytes());
                b[8..].copy_from_slice(&r.hi.to_le_bytes());
                let mut v = [0u8; $n];
                v.copy_from_slice(&b[..$n]);
                Some(Fixed(v))
            }
        }
    };
}
fixed_leaf!(LObjectId, Kind::ObjectIdNull, L::ArrayObjectIdNull_SIZE, 12, object_id);
fixed_leaf!(LUuid, Kind::UuidNull, L::ArrayUUIDNull_SIZE, 16, uuid);
