//! The condition functors of `query_conditions.hpp` for two values of any type, and the types that the conditions of columns
//! compare.

use crate::mixed::{compare, types_are_comparable};
use crate::query::nodes::Op;
use crate::types::{Mixed};
use crate::unicode::Folded;

/// A value type with the C++ comparison operators the functors use.
pub(crate) trait Cmp {
    fn eq(&self, o: &Self) -> bool;
    fn lt(&self, o: &Self) -> bool;
    fn ne(&self, o: &Self) -> bool {
        !self.eq(o)
    }
    fn gt(&self, o: &Self) -> bool {
        o.lt(self)
    }
    fn le(&self, o: &Self) -> bool {
        !o.lt(self)
    }
    fn ge(&self, o: &Self) -> bool {
        !self.lt(o)
    }
}
macro_rules! cmp_prim {
    ($($t:ty),*) => {$(
        impl Cmp for $t {
            fn eq(&self, o: &Self) -> bool { *self == *o }
            fn lt(&self, o: &Self) -> bool { *self < *o }
            fn ne(&self, o: &Self) -> bool { *self != *o }
            fn gt(&self, o: &Self) -> bool { *self > *o }
            fn le(&self, o: &Self) -> bool { *self <= *o }
            fn ge(&self, o: &Self) -> bool { *self >= *o }
        }
    )*};
}
cmp_prim!(i64, f32, f64, bool);
impl Cmp for crate::abi::decimal::Decimal128 {
    fn eq(&self, o: &Self) -> bool {
        crate::decimal128::eq(self, o)
    }
    fn ne(&self, o: &Self) -> bool {
        crate::decimal128::ne(self, o)
    }
    fn lt(&self, o: &Self) -> bool {
        crate::decimal128::lt(self, o)
    }
    fn gt(&self, o: &Self) -> bool {
        crate::decimal128::gt(self, o)
    }
    fn le(&self, o: &Self) -> bool {
        crate::decimal128::le(self, o)
    }
    fn ge(&self, o: &Self) -> bool {
        crate::decimal128::ge(self, o)
    }
}
/// `ObjectId` (12 bytes) and `UUID` (16 bytes): `memcmp` order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Fixed<const N: usize>(pub(crate) [u8; N]);
impl<const N: usize> Fixed<N> {
    /// The value, which must be of the type with this number of bytes.
    pub(crate) fn of_mixed(value: &Mixed) -> Self {
        let bytes = value.payload().map(u64::to_ne_bytes);
        Fixed(core::array::from_fn(|ndx| bytes.as_flattened()[ndx]))
    }

    pub(crate) fn into_mixed(self, data_type: i32) -> Mixed<'static> {
        let mut words = [[0; 8]; 2];
        words.as_flattened_mut()[..N].copy_from_slice(&self.0);
        Mixed::new(data_type, words.map(u64::from_ne_bytes))
    }
}
impl<const N: usize> Cmp for Fixed<N> {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0
    }
    fn lt(&self, o: &Self) -> bool {
        self.0 < o.0
    }
}

/// The texts or the binaries of two values, if both have one.
fn both_bytes<'a>(a: &Mixed<'a>, b: &Mixed<'a>) -> Option<(&'a [u8], &'a [u8])> {
    let have_same_type = a.data_type() == b.data_type();
    if have_same_type { a.bytes().zip(b.bytes()) } else { None }
}

impl Op {
    /// `TCond()(const QueryValue& m1, const QueryValue& m2)`. For the operators that look for a text in another one, `m1` is what
    /// they look for.
    pub(crate) fn test(self, m1: &Mixed, m2: &Mixed) -> bool {
        let are_null = || m1.is_null() && m2.is_null();
        let order = || types_are_comparable(m1, m2).then(|| compare(m1, m2));
        match self {
            Op::Equal => are_null() || order() == Some(0),
            Op::NotEqual => !Op::Equal.test(m1, m2),
            Op::Greater => order().is_some_and(|order| order > 0),
            Op::Less => order().is_some_and(|order| order < 0),
            Op::GreaterEqual => are_null() || order().is_some_and(|order| order >= 0),
            Op::LessEqual => are_null() || order().is_some_and(|order| order <= 0),
            Op::NotEqualIns => !Op::EqualIns.test(m1, m2),
            Op::EqualIns => match both_bytes(m1, m2) {
                Some((needle, text)) => self.is_in(needle, text),
                None => are_null() || order() == Some(0),
            },
            Op::Contains | Op::ContainsIns if m1.is_null() => !m2.is_null(),
            Op::Like | Op::LikeIns if are_null() => true,
            _ => both_bytes(m1, m2).is_some_and(|(needle, text)| self.is_in(needle, text)),
        }
    }

    /// The operators of texts. All of them but `Like` are true if a part of the text is the needle.
    fn is_in(self, needle: &[u8], text: &[u8]) -> bool {
        let len = needle.len();
        match self {
            Op::Like => crate::string_data::like(text, needle, None),
            // In C++, the case mapping of a text that is not UTF-8 is an empty string.
            Op::LikeIns => Folded::new(needle).unwrap_or_default().is_like(text),
            Op::BeginsWith => text.starts_with(needle),
            Op::EndsWith => text.ends_with(needle),
            Op::Contains => len == 0 || text.windows(len).any(|part| part == needle),
            Op::EqualIns => text.len() == len && Folded::lossy(needle).equals(text),
            Op::BeginsWithIns => text.get(..len).is_some_and(|part| Folded::lossy(needle).equals(part)),
            Op::EndsWithIns => {
                let part = text.len().checked_sub(len).map(|start| &text[start..]);
                part.is_some_and(|part| Folded::lossy(needle).equals(part))
            }
            Op::ContainsIns => len == 0 || {
                let needle = Folded::lossy(needle);
                text.windows(len).any(|part| needle.equals(part))
            },
            _ => false,
        }
    }
}
