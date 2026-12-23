//! `BPlusTree<ObjKey>` as an element type: the leaf is an
//! `ArrayKeyNonNullable` (`ArrayKeyBase<0>`: keys stored as they are, unlike
//! the cluster's `ArrayKey`, which stores `key + 1`). The tree's vtables and
//! out-of-line members stay in the C++ objects that define them; the list
//! reaches the leaves through `bpt.rs`, as the inline members do.

use crate::abi::array::{ArrayPtr, MemRef};
use crate::bpt::{self, Bpt};
use crate::cluster::leaf::Kind;
use crate::collection_parent::elem::{Elem, Leaf};
use crate::collection_parent::M;

pub(crate) struct KeyE;

/// `ObjKey` (null is -1) in a `Mixed`: `Mixed(ObjKey)` is null for a null
/// key, else a `type_Link`.
const MT_LINK: u32 = crate::abi::layout::DataType_Link as u32 + 1;
const NULL_KEY: i64 = -1;

extern "C" {
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEEE"]
    static TREE_VT: [*const u8; 0];
    #[link_name = "_ZTVN5realm9BPlusTreeINS_6ObjKeyEE8LeafNodeE"]
    static LEAF_VT: [*const u8; 0];
}

/// The `Array` inside the leaf (after `ArrayPayload`'s vptr).
#[inline]
unsafe fn arr(a: *mut u8) -> ArrayPtr {
    ArrayPtr(a.add(8))
}

impl Elem for KeyE {
    type V = i64;
    const TREE_SIZE: usize = 0xc8;
    const LEAF: Leaf = Leaf::Fixed(0x48);
    unsafe fn tree_vt() -> *const u8 {
        (&raw const TREE_VT).cast()
    }
    unsafe fn leaf_vt() -> *const u8 {
        (&raw const LEAF_VT).cast()
    }
    unsafe fn get_uncached(t: *const u8, n: usize) -> i64 {
        bpt::get_uncached::<KeyE>(t as *mut u8, n)
    }
    fn insert_fun() -> *const u8 {
        insert_trampoline as *const u8
    }
    /// `value_is_null(ObjKey)`: `!key`
    fn is_null(v: &i64) -> bool {
        *v == NULL_KEY
    }
    fn eq(a: &i64, b: &i64) -> bool {
        a == b
    }
    fn lt(a: &i64, b: &i64) -> bool {
        a < b
    }
    fn default_value(_: bool) -> i64 {
        NULL_KEY
    }
    fn to_mixed(v: i64) -> M {
        if v != NULL_KEY {
            M::with(MT_LINK, v)
        } else {
            M::NULL
        }
    }
    fn from_mixed(m: &M) -> i64 {
        m.w[0] as i64
    }
}

impl Bpt for KeyE {
    const KIND: Kind = Kind::Key;
    unsafe fn get(a: *mut u8, i: usize) -> i64 {
        arr(a).get(i)
    }
    unsafe fn set(a: *mut u8, i: usize, v: i64) {
        arr(a).set(i, v)
    }
    unsafe fn insert(a: *mut u8, i: usize, v: i64) {
        arr(a).insert(i, v)
    }
    unsafe fn find_first(a: *mut u8, v: i64, b: usize, e: usize) -> usize {
        arr(a).find_first(v, b, e)
    }
    unsafe fn size(a: *mut u8) -> usize {
        arr(a).size()
    }
    unsafe fn clear(a: *mut u8) {
        arr(a).truncate(0)
    }
    unsafe fn init_from_mem(a: *mut u8, mem: MemRef) {
        arr(a).init_from_mem(mem)
    }
}

/// The `FunctionRef` trampoline of `BPlusTree<ObjKey>::insert`'s lambda.
#[export_name = "_ZZN5realm4util11FunctionRefIFmPNS_13BPlusTreeNodeEmEEC4IRZNS_9BPlusTreeINS_6ObjKeyEE6insertEmS8_EUlS3_mE_EEOT_ENUlPvS3_mE_4_FUNESE_S3_m"]
pub unsafe extern "C-unwind" fn insert_trampoline(obj: *mut u8, node: *mut u8, ndx: usize) -> usize {
    bpt::insert_fun::<KeyE>(obj, node, ndx)
}

/// `_impl::virtual2real(const BPlusTree<ObjKey>*, size_t)`
pub(crate) unsafe fn virtual2real(tree: *const u8, ndx: usize) -> usize {
    crate::collection::virtual2real_tree(tree, ndx)
}

/// `ObjKey BPlusTree<ObjKey>::get(size_t) const`
#[export_name = "_ZNK5realm9BPlusTreeINS_6ObjKeyEE3getEm"]
pub unsafe extern "C-unwind" fn get(this: *mut u8, n: usize) -> i64 {
    bpt::get::<KeyE>(this, n)
}
