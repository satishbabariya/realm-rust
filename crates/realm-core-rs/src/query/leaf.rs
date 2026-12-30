//! How the values in a leaf of a cluster are read, for each type of column.

use crate::abi::array::ArrayPtr;
use crate::abi::layout as L;
use crate::array_timestamp::Timestamp;

pub(crate) trait LeafT {
    /// The type of the values.
    type V: Copy;
    /// Element `i` of the leaf at `p`.
    ///
    /// # Safety
    /// `p` points to a constructed, initialized leaf of this type; `i` is
    /// less than its size.
    unsafe fn get(p: *const u8, i: usize) -> Self::V;
}

/// `ArrayIntNull`: the null value is element 0, values start at 1.
pub(crate) struct LIntNull;
impl LeafT for LIntNull {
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
    type V = f64;
    unsafe fn get(p: *const u8, i: usize) -> f64 {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            ArrayPtr(p.cast_mut()).data().cast::<f64>().add(i).read_unaligned()
        }
    }
}

/// `ArrayBoolNull`: 3 is null.
pub(crate) struct LBoolNull;
impl LeafT for LBoolNull {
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
