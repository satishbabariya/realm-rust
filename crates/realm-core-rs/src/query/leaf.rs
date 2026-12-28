//! The leaf accessors the node templates hold in `std::optional<LeafType>
//! m_leaf`: placement construction (`m_leaf.emplace(alloc)`), destruction
//! (`m_leaf.reset()` / `~optional`) and `get(i)`.
//!
//! `std::optional<T>` keeps its engaged flag right after the payload.

use super::cond::Fixed;
use crate::abi::array::ArrayPtr;
use crate::abi::decimal::Decimal128;
use crate::abi::layout as L;
use crate::array_string_short::StringData;
use crate::array_timestamp::Timestamp;
use crate::cluster::leaf::{construct_at, Kind};

extern "C-unwind" {
    #[link_name = "_ZN5realm14ArrayTimestampD1Ev"]
    fn array_timestamp_d1(this: *mut u8);
}

/// `BasicArray<T>`: `Node` (56 bytes), then the `ArrayPayload` vptr
/// (verified against `FloatDoubleNode::cluster_changed`'s disassembly).
const BASIC_ARRAY_PAYLOAD: usize = 56;

pub(crate) trait LeafT {
    const KIND: Kind;
    const SIZE: usize;
    /// Offset of the `ArrayPayload` base that `Cluster::init_leaf` takes.
    const PAYLOAD: usize = 0;
    type V: Copy;
    /// Element `i` of the leaf at `p`.
    ///
    /// # Safety
    /// `p` points to a constructed, initialized leaf of this type; `i` is
    /// less than its size.
    unsafe fn get(p: *const u8, i: usize) -> Self::V;
    /// `~LeafType()`: only the composite leaves own anything.
    ///
    /// # Safety
    /// `p` points to a constructed leaf of this type, not used again.
    unsafe fn destroy(p: *mut u8) {
        let _ = p;
    }
}

/// `std::optional<LeafType>` at `p`.
pub(crate) struct OptLeaf<T: LeafT>(pub(crate) *mut u8, core::marker::PhantomData<T>);
impl<T: LeafT> Clone for OptLeaf<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: LeafT> Copy for OptLeaf<T> {}
impl<T: LeafT> OptLeaf<T> {
    #[inline]
    pub(crate) fn at(p: *mut u8) -> Self {
        OptLeaf(p, core::marker::PhantomData)
    }
    /// Whether a leaf is held.
    ///
    /// # Safety
    /// `self` points to an initialized `std::optional<LeafType>`.
    #[inline]
    pub(crate) unsafe fn engaged(self) -> bool {
        // SAFETY: the caller guarantees the optional; its flag follows the leaf.
        unsafe { *self.0.add(T::SIZE) != 0 }
    }
    /// `reset()`
    ///
    /// # Safety
    /// `self` points to an initialized `std::optional<LeafType>`.
    pub(crate) unsafe fn reset(self) {
        // SAFETY: the caller guarantees the optional; an engaged one holds a leaf.
        unsafe {
            if self.engaged() {
                *self.0.add(T::SIZE) = 0;
                T::destroy(self.0);
            }
        }
    }
    /// `emplace(alloc)`
    ///
    /// # Safety
    /// `self` points to an initialized `std::optional<LeafType>`; `alloc`
    /// points to a live `Allocator` that outlives the leaf.
    pub(crate) unsafe fn emplace(self, alloc: *const u8) {
        // SAFETY: the caller guarantees the optional and the allocator.
        unsafe {
            self.reset();
            construct_at(self.0, T::KIND, alloc);
            *self.0.add(T::SIZE) = 1;
        }
    }
    /// Default construction (disengaged).
    ///
    /// # Safety
    /// `self` points to storage for a `std::optional<LeafType>`.
    pub(crate) unsafe fn init(self) {
        // SAFETY: the caller guarantees the storage.
        unsafe { *self.0.add(T::SIZE) = 0 }
    }
    /// Element `i` of the held leaf.
    ///
    /// # Safety
    /// `self` holds an initialized leaf; `i` is less than its size.
    #[inline]
    pub(crate) unsafe fn get(self, i: usize) -> T::V {
        // SAFETY: the caller guarantees the leaf and the index.
        unsafe { T::get(self.0, i) }
    }
    #[inline]
    pub(crate) fn ptr(self) -> *mut u8 {
        self.0
    }
}

pub(crate) struct LInt;
impl LeafT for LInt {
    const PAYLOAD: usize = L::Array_SIZE;
    const KIND: Kind = Kind::Int;
    const SIZE: usize = L::ArrayInteger_SIZE;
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
    const PAYLOAD: usize = L::Array_SIZE;
    const KIND: Kind = Kind::IntNull;
    const SIZE: usize = L::ArrayIntNull_SIZE;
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
    const PAYLOAD: usize = BASIC_ARRAY_PAYLOAD;
    const KIND: Kind = Kind::Float;
    const SIZE: usize = L::BasicArrayFloat_SIZE;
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
    const PAYLOAD: usize = BASIC_ARRAY_PAYLOAD;
    const KIND: Kind = Kind::Double;
    const SIZE: usize = L::BasicArrayDouble_SIZE;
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
    const SIZE: usize = L::ArrayBinary_SIZE;
    type V = StringData;
    unsafe fn get(p: *const u8, i: usize) -> StringData {
        // SAFETY: `LeafT::get`'s contract.
        unsafe {
            let b = crate::array_binary::get(p, i);
            StringData { data: b.data, size: b.size }
        }
    }
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: `LeafT::destroy`'s contract.
        unsafe {
            crate::array_binary::blob_classes::dtor_d1(p)
        }
    }
}

/// `ArrayBoolNull`: 3 is null.
pub(crate) struct LBoolNull;
impl LeafT for LBoolNull {
    const PAYLOAD: usize = L::Array_SIZE;
    const KIND: Kind = Kind::BoolNull;
    const SIZE: usize = L::ArrayBoolNull_SIZE;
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
    const SIZE: usize = L::ArrayTimestamp_SIZE;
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
    unsafe fn destroy(p: *mut u8) {
        // SAFETY: `LeafT::destroy`'s contract.
        unsafe {
            array_timestamp_d1(p)
        }
    }
}

pub(crate) struct LDecimal;
impl LeafT for LDecimal {
    const KIND: Kind = Kind::Decimal;
    const SIZE: usize = L::ArrayDecimal128_SIZE;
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
            const SIZE: usize = $size;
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

