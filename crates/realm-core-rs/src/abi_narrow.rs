//! Sub-`int` arguments at the C++ boundary.
//!
//! GCC passes `bool`, `char`, `short` and enums with an 8- or 16-bit
//! underlying type with the upper bits of the argument register undefined.
//! rustc, like clang, marks `bool`/`u8`/`i8`/`u16`/`i16` parameters
//! `zeroext`/`signext`, so LLVM assumes the caller extended them. Every
//! function C++ calls therefore takes such a parameter as a full `u32`
//! register and truncates it. Generic exports (one macro body for many
//! element types) do the same through `Narrow`: `<T as Narrow>::Reg` is the
//! register type and `from_reg` the truncation, the identity for every type
//! that is not narrow.

pub trait Narrow: Sized {
    type Reg;
    fn from_reg(r: Self::Reg) -> Self;
}

impl Narrow for bool {
    type Reg = u32;
    #[inline(always)]
    fn from_reg(r: u32) -> bool {
        r as u8 != 0
    }
}
impl Narrow for u8 {
    type Reg = u32;
    #[inline(always)]
    fn from_reg(r: u32) -> u8 {
        r as u8
    }
}
impl Narrow for i8 {
    type Reg = u32;
    #[inline(always)]
    fn from_reg(r: u32) -> i8 {
        r as u8 as i8
    }
}
impl Narrow for u16 {
    type Reg = u32;
    #[inline(always)]
    fn from_reg(r: u32) -> u16 {
        r as u16
    }
}
impl Narrow for i16 {
    type Reg = u32;
    #[inline(always)]
    fn from_reg(r: u32) -> i16 {
        r as u16 as i16
    }
}

/// `Narrow` for types that are passed whole.
#[macro_export]
macro_rules! narrow_identity {
    ($($t:ty),* $(,)?) => {
        $(impl $crate::abi_narrow::Narrow for $t {
            type Reg = $t;
            #[inline(always)]
            fn from_reg(r: $t) -> $t {
                r
            }
        })*
    };
}
narrow_identity!(i32, u32, i64, u64, usize, isize, f32, f64);
impl<T> Narrow for *const T {
    type Reg = *const T;
    #[inline(always)]
    fn from_reg(r: *const T) -> *const T {
        r
    }
}
impl<T> Narrow for *mut T {
    type Reg = *mut T;
    #[inline(always)]
    fn from_reg(r: *mut T) -> *mut T {
        r
    }
}
#[cfg(not(test))]
narrow_identity!(
    crate::array_mixed::Mixed,
    crate::array_string_short::StringData,
    crate::array_timestamp::Timestamp,
    crate::abi::decimal::Decimal128,
);
