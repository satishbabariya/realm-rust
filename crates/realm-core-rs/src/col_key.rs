//! The parts of a `ColKey`.

#![forbid(unsafe_code)]

pub(crate) const COLKEY_NULL: i64 = 0x7fff_ffff_ffff_ffff;
pub(crate) const TABLEKEY_NULL: u32 = 0x7fff_ffff;

#[inline]
pub(crate) fn col_index(ck: i64) -> usize {
    (ck as u64 & 0xffff) as usize
}
#[inline]
pub(crate) fn col_type(ck: i64) -> i32 {
    ((ck as u64 >> 16) & 0x3f) as i32
}
#[inline]
pub(crate) fn col_attrs(ck: i64) -> u32 {
    ((ck as u64 >> 22) & 0xff) as u32
}
pub(crate) fn is_nullable(ck: i64) -> bool {
    col_attrs(ck) & ATTR_NULLABLE != 0
}
pub(crate) const ATTR_INDEXED: u32 = 1;
pub(crate) const ATTR_NULLABLE: u32 = 16;
pub(crate) const ATTR_LIST: u32 = 32;
pub(crate) const ATTR_DICTIONARY: u32 = 64;
pub(crate) const ATTR_SET: u32 = 128;
pub(crate) const ATTR_FULLTEXT_INDEXED: u32 = 256;
pub(crate) const ATTR_COLLECTION: u32 = ATTR_LIST | ATTR_DICTIONARY | ATTR_SET;
